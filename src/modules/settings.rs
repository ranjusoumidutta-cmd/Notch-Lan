//! Settings tab: the options people change most, without opening config.toml.
//!
//! Every control writes through `Effects::save_config`, which edits one value
//! in config.toml (keeping comments) and lets the normal hot reload apply it.
//! The Gemini key goes to `%APPDATA%\DynamicNotch\.env`, never to the config.

use std::any::Any;
use std::time::Instant;

use super::gemini;
use super::widgets::{chip, segmented, slider, slider_shown, switch, toml_str, TextField};
use super::{Cx, Key, Module, ModuleId, SystemEvent};
use crate::config::{self, Config};
use crate::gfx::{Icon, TextStyle};
use crate::sys::{dotenv, shell_open};
use crate::ui::{ButtonStyle, Input, Stop, StopKind, Ui};
use crate::updater;
use crate::util::{app_dir, palette, Color, Rect, SendHwnd};

#[path = "settings_sys.rs"]
mod sys_pages;

const ID: ModuleId = "settings";
const ROW_H: f32 = 36.0;
// (p631: 38 from row to row, as in Apple's System Settings, was 40)
const ROW_GAP: f32 = 2.0;
/// p622: the room the Liquid Glass slider takes above the rest of its page (a row and a gap, so it is a group of its own).
const LIQUID_ROWS: f32 = 1.4;
const TAB_H: f32 = 32.0;
const FOOT_H: f32 = 22.0;
/// p635: the ring round what the keys are on: the accent colour (it was always blue).
fn ring() -> Color {
    crate::gfx::accent().alpha(0.9)
}
/// Small helping words: grey, and still readable (at least 4.8:1 on this window's boxes, dark and light).
const FAINT: Color = Color::white(0.56);
/// The words of a page (see `sys_pages::TEXT`).
const TEXT: Color = Color::white(0.85);
/// Whatever the keyboard is on has a ring of this colour (at least 3:1 on the window, dark and light).
const MAX_HOME: usize = 4;
const MAX_NOTCH: usize = 3;

/// Widgets that can sit on the closed notch: (config id, label).
const NOTCH_CHOICES: [(&str, &str); 7] = [
    ("clock", "Clock"),
    ("date", "Date"),
    ("battery", "Battery"),
    ("weather", "Weather"),
    ("wifi", "Wi-Fi"),
    ("bluetooth", "Bluetooth"),
    ("notes", "Notes"),
];

/// Widgets that can be placed on the home page: (config id, label).
const HOME_CHOICES: [(&str, &str); 9] = [
    ("weather", "Weather"),
    ("stats", "System stats"),
    ("timer", "Timer"),
    ("control", "Wi-Fi & Bluetooth"),
    ("notes", "Notes"),
    ("clipboard", "Clipboard"),
    ("downloads", "Downloads"),
    ("shelf", "Shelf"),
    ("ports", "Dev servers"),
];

/// Modules that can be switched on and off: (config id, label).
const MODULE_CHOICES: [(&str, &str); 21] = [
    ("media", "Media"),
    ("timer", "Timer"),
    ("downloads", "Downloads"),
    ("clipboard", "Clipboard"),
    ("shelf", "Shelf"),
    ("voice", "Dictation"),
    ("ai", "Ask AI"),
    ("gemini", "Gemini"),
    ("weather", "Weather"),
    ("control", "Wi-Fi & Bluetooth"),
    ("notifications", "Notifications"),
    ("mirror", "Mirror (camera tab)"),
    ("notes", "Notes"),
    ("greeting", "Unlock greeting"),
    ("stats", "System stats"),
    ("ports", "Dev servers"),
    ("privacy", "Mic & camera"),
    ("battery", "Battery"),
    ("locks", "Lock keys"),
    ("osd", "Volume & brightness"),
    ("devices", "USB drives"),
];

/// Tabs that can be reordered: (config id, label), in the default order.
const TAB_CHOICES: [(&str, &str); 13] = [
    ("timer", "Timer"),
    ("voice", "Dictation"),
    ("clipboard", "Clipboard"),
    ("downloads", "Downloads"),
    ("shelf", "Shelf"),
    ("ports", "Dev Servers"),
    ("ai", "Ask AI"),
    ("gemini", "Gemini"),
    ("weather", "Weather"),
    ("control", "Wi-Fi & BT"),
    ("notes", "Notes"),
    ("notifications", "Notifications"),
    ("mirror", "Mirror"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    None,
    City,
    Name,
    Key,
    Model,
    GKey,
    TKey,
    CfKey,
    OrKey,
    OrModel,
    GModel,
    ComboTarget,
    ComboFind,
    /// p590: the sidebar's search field.
    Find,
    /// p591: the Windows pages' text box and password box.
    SysText,
    SysPw,
}

/// Where the "Check for updates" button stands.
enum Update {
    Idle,
    Checking,
    UpToDate,
    Available { tag: String, installer: Option<String>, page: String, notes: String },
    Installing,
    Failed(String),
}

/// What the keyboard (or a mouse's side buttons) asks of the window.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Nav {
    /// Tab, or Shift+Tab.
    Next {
        back: bool,
    },
    /// Space or Enter.
    Press,
    Esc,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Back,
    Forward,
    Find,
    Undo,
}

thread_local! {
    /// What was asked since the last drawing (the page acts on it as it draws).
    static NAVS: std::cell::RefCell<Vec<Nav>> = const { std::cell::RefCell::new(Vec::new()) };
    static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static TITLE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub fn nav(n: Nav) {
    NAVS.with(|v| v.borrow_mut().push(n));
}

/// Is the window the one in front (its chosen page is blue then, and grey behind other windows)?
pub fn set_active(on: bool) {
    ACTIVE.with(|a| a.set(on));
}

/// What the window's title bar says: the page that is open.
pub fn window_title() -> String {
    let t = TITLE.with(|t| t.borrow().clone());
    if t.is_empty() {
        "Settings".into()
    } else {
        format!("{t} \u{2013} Settings")
    }
}

/// The parts of the window the keyboard goes round, in order.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Search,
    List,
    Head,
    Page,
}

/// A control as the keyboard remembers it: its part of the window and its place there (however far it is scrolled).
type StopId = (Part, i32, i32);

/// What to do to a control once it is where it can be clicked.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Press,
    /// Choose this one of a few.
    Pick(usize, usize),
    /// Put the slider here.
    Slide(f32),
}

/// Something just changed that can be put back: the settings as they were.
type Before = Vec<(String, String, String)>;

/// A saved key that is about to be removed (asked first: a removed key can't be brought back).
#[derive(Clone, Copy, PartialEq, Debug)]
enum SavedKey {
    Gemini,
    Groq,
    Tavily,
    Cloudflare,
    OpenRouter,
}

pub struct Settings {
    tab: usize,
    update: Update,
    cfg: Config,
    city: TextField,
    name: TextField,
    key: TextField,
    model: TextField,
    gkey: TextField,
    tkey: TextField,
    cfkey: TextField,
    orkey: TextField,
    ormodel: TextField,
    gmodel: TextField,
    /// The keys recorded for a new combo ("Win+B"), or nothing yet.
    combo_keys: String,
    combo_target: TextField,
    /// Searching the list of apps.
    combo_find: TextField,
    /// The name and path of an app picked from the list.
    combo_label: String,
    combo_path: String,
    picker: bool,
    /// The slice of the radial menu the apps menu is choosing for.
    radial_slot: Option<usize>,
    wdrag: bool,
    pick_scroll: f32,
    apps: std::sync::Arc<std::sync::Mutex<Option<Vec<(String, String)>>>>,
    app_list: Vec<(String, String)>,
    apps_started: bool,
    apps_loaded: bool,
    /// Waiting for the user to press the keys.
    recording: bool,
    focus: Focus,
    /// How far the current tab is scrolled (a whole number of rows) when it is taller than the page.
    scroll: f32,
    has_key: bool,
    has_gkey: bool,
    has_tkey: bool,
    has_cfkey: bool,
    has_orkey: bool,
    status: Option<(String, Instant, bool)>,
    hwnd: SendHwnd,
    /// p590: the pages opened, for back and forward, and where in that list we are.
    hist: Vec<usize>,
    hpos: usize,
    /// p590: the sidebar's scroll, its search field and the first page it finds, and the last search.
    side_scroll: f32,
    find: TextField,
    find_first: Option<usize>,
    last_find: String,
    /// p590: Windows' settings for the Windows page that is open, and how tall that page came out.
    sys: Option<sys_pages::Sys>,
    sys_h: f32,
    /// p590: a page to open at the next drawing (Enter in the search field).
    pending_go: Option<usize>,
    /// p591: the Windows pages' text box (a proxy, the PC's name, a search) and password box (Wi-Fi), whether
    /// Enter was pressed in one, and what the next page opened is about (a network, an app, a display).
    sysf: TextField,
    syspw: TextField,
    sys_enter: bool,
    next_sel: String,
    /// The controls drawn last time, in reading order, with where each is; the one the keyboard is on, and whether
    /// its ring shows (it does once the keyboard is used, until the pointer is).
    stops: Vec<(StopId, Stop)>,
    kb: Option<StopId>,
    kb_show: bool,
    /// What the keyboard is about to do to a control, where that was last time (it waits for a page to stop
    /// scrolling), and since when.
    act: Option<(StopId, Act)>,
    act_at: Option<Rect>,
    act_t0: Instant,
    /// A slider moved with the arrows is put there when they rest.
    slide_t0: Option<Instant>,
    /// A key went to a text box since the last drawing.
    typed: bool,
    /// The pages the sidebar lists, in order, and whether to bring the open one into view there.
    side_pages: Vec<usize>,
    side_show: bool,
    view_h: f32,
    content_h: f32,
    /// The scroll bar being dragged ("page" or the sidebar's) and where on it the pointer took hold.
    bar_drag: Option<(bool, f32)>,
    /// What the last change can be put back to, and since when that is offered.
    undo: Option<Before>,
    /// "Remove this key?", being asked.
    asking: Option<(crate::winnative::Job<bool>, SavedKey)>,
}

impl Settings {
    pub fn new() -> Self {
        Self {
            tab: 0,
            update: Update::Idle,
            cfg: Config::default(),
            city: TextField::new(80),
            name: TextField::new(24),
            key: TextField::new(200).masked(),
            model: TextField::new(80),
            gkey: TextField::new(200).masked(),
            tkey: TextField::new(200).masked(),
            cfkey: TextField::new(300).masked(),
            orkey: TextField::new(200).masked(),
            ormodel: TextField::new(120),
            gmodel: TextField::new(80),
            combo_keys: String::new(),
            combo_target: TextField::new(260),
            combo_find: TextField::new(60),
            combo_label: String::new(),
            combo_path: String::new(),
            picker: false,
            radial_slot: None,
            wdrag: false,
            pick_scroll: 0.0,
            apps: std::sync::Arc::new(std::sync::Mutex::new(None)),
            app_list: Vec::new(),
            apps_started: false,
            apps_loaded: false,
            recording: false,
            focus: Focus::None,
            scroll: 0.0,
            has_key: false,
            has_gkey: false,
            has_tkey: false,
            has_cfkey: false,
            has_orkey: false,
            status: None,
            hwnd: SendHwnd(0),
            hist: Vec::new(),
            hpos: 0,
            side_scroll: 0.0,
            find: TextField::new(40),
            find_first: None,
            last_find: String::new(),
            sys: None,
            sys_h: 0.0,
            pending_go: None,
            sysf: TextField::new(200),
            syspw: TextField::new(64).masked(),
            sys_enter: false,
            next_sel: String::new(),
            stops: Vec::new(),
            kb: None,
            kb_show: false,
            act: None,
            act_at: None,
            act_t0: Instant::now(),
            slide_t0: None,
            typed: false,
            side_pages: Vec::new(),
            side_show: false,
            view_h: 0.0,
            content_h: 0.0,
            bar_drag: None,
            undo: None,
            asking: None,
        }
    }

    fn say(&mut self, text: &str, good: bool) {
        self.status = Some((text.to_string(), Instant::now(), good));
        self.undo = None;
    }

    /// Say what was changed, and offer to put it back (Undo, or Ctrl+Z).
    fn say_undo(&mut self, text: &str, before: Before) {
        self.say(text, true);
        self.undo = Some(before);
    }

    fn undo_now(&mut self, ui: &mut Ui) {
        if let Some(before) = self.undo.take() {
            for (section, key, value) in before {
                put(ui, &section, &key, value);
            }
            self.say("Put back", true);
        }
    }

    /// Ask before a saved key is removed (on a thread of its own, so the window goes on drawing).
    fn ask_remove(&mut self, which: SavedKey) {
        if self.asking.is_some() {
            return;
        }
        let name = match which {
            SavedKey::Gemini => "Gemini",
            SavedKey::Groq => "Groq",
            SavedKey::Tavily => "Tavily",
            SavedKey::Cloudflare => "Cloudflare",
            SavedKey::OpenRouter => "OpenRouter",
        };
        let job = crate::winnative::job(move || {
            sys_pages::confirm(
                &format!("Remove the saved {name} key?"),
                &format!("Siri can't use {name} until you paste a key again."),
            )
        });
        self.asking = Some((job, which));
    }

    /// The answer came: remove the key, or leave it.
    fn asked(&mut self, ui: &mut Ui) {
        let Some((job, which)) = &self.asking else { return };
        let Some(yes) = crate::winnative::ready(job) else {
            ui.animate_slow();
            return;
        };
        let which = *which;
        self.asking = None;
        if !yes {
            return;
        }
        match which {
            SavedKey::Gemini => {
                dotenv::set_saved(gemini::KEY_VAR, "");
                self.has_key = dotenv::get_saved_first(gemini::KEY_VAR).is_some();
                ui.bus.to_module("gemini", gemini::KeyChanged);
                self.say("Gemini key removed", true);
            }
            SavedKey::Groq => {
                dotenv::set_saved(crate::sys::stt::KEY_VAR, "");
                self.has_gkey = dotenv::get_saved_first(crate::sys::stt::KEY_VAR).is_some();
                self.say("Groq key removed", true);
            }
            SavedKey::Tavily => {
                dotenv::set_saved("TAVILY_API_KEY", "");
                self.has_tkey = dotenv::get_saved_first("TAVILY_API_KEY").is_some();
                self.say("Tavily key removed", true);
            }
            SavedKey::Cloudflare => {
                dotenv::set_saved(dotenv::CF_ACCOUNT_VAR, "");
                dotenv::set_saved(dotenv::CF_TOKEN_VAR, "");
                self.has_cfkey = false;
                self.say("Cloudflare key removed", true);
            }
            SavedKey::OpenRouter => {
                dotenv::set_saved(dotenv::OR_KEY_VAR, "");
                self.has_orkey = false;
                self.say("OpenRouter key removed", true);
            }
        }
    }

    fn sync_fields(&mut self) {
        if self.focus != Focus::City {
            self.city.set(&self.cfg.weather.city);
        }
        if self.focus != Focus::Name {
            self.name.set(&self.cfg.greeting.name);
        }
        if self.focus != Focus::Model {
            self.model.set(&self.cfg.gemini.model);
        }
        if self.focus != Focus::GModel {
            self.gmodel.set(&self.cfg.gemini.groq_model);
        }
        if self.focus != Focus::OrModel {
            self.ormodel.set(&self.cfg.gemini.or_model);
        }
    }

    fn save_gkey(&mut self) {
        // (several keys may be pasted, separated by commas)
        let key: String = self.gkey.text().chars().filter(|c| !c.is_whitespace()).collect();
        let parts: Vec<&str> = key.split(',').filter(|k| !k.is_empty()).collect();
        let key = parts.join(",");
        if parts.is_empty() || parts.iter().any(|k| k.len() < 20 || !k.starts_with("gsk_")) {
            self.say("That doesn't look like a Groq API key (gsk_\u{2026})", false);
        } else if dotenv::set_saved(crate::sys::stt::KEY_VAR, &key) {
            self.gkey.clear();
            self.has_gkey = true;
            self.say("Groq key saved", true);
        } else {
            self.say("Couldn't save the key", false);
        }
    }

    fn save_tkey(&mut self) {
        let key: String = self.tkey.text().chars().filter(|c| !c.is_whitespace()).collect();
        if key.len() < 20 || !key.starts_with("tvly-") {
            self.say("That doesn't look like a Tavily API key (tvly-\u{2026})", false);
        } else if dotenv::set_saved("TAVILY_API_KEY", &key) {
            self.tkey.clear();
            self.has_tkey = true;
            self.say("Tavily key saved", true);
        } else {
            self.say("Couldn't save the key", false);
        }
    }

    /// Cloudflare: the account ID (32 letters and numbers) and the API token, pasted together (a space between them).
    fn save_cfkey(&mut self) {
        let text = self.cfkey.text();
        let parts: Vec<&str> =
            text.split(|c: char| c.is_whitespace() || c == ',' || c == '|').filter(|s| !s.is_empty()).collect();
        let acct = parts.iter().find(|p| p.len() == 32 && p.chars().all(|c| c.is_ascii_hexdigit())).copied();
        let token = parts.iter().find(|p| Some(**p) != acct && p.len() >= 30).copied();
        match (acct, token) {
            (Some(a), Some(t)) => {
                if dotenv::set_saved(dotenv::CF_ACCOUNT_VAR, a) && dotenv::set_saved(dotenv::CF_TOKEN_VAR, t) {
                    self.cfkey.clear();
                    self.has_cfkey = true;
                    self.say("Cloudflare saved", true);
                } else {
                    self.say("Couldn't save the key", false);
                }
            }
            (None, _) => self.say("Paste your account ID (32 letters and numbers) and your API token", false),
            (_, None) => self.say("That doesn't look like a Cloudflare API token", false),
        }
    }

    fn save_orkey(&mut self) {
        let key: String = self.orkey.text().chars().filter(|c| !c.is_whitespace()).collect();
        if key.len() < 20 || !key.starts_with("sk-or-") {
            self.say("That doesn't look like an OpenRouter key (sk-or-\u{2026})", false);
        } else if dotenv::set_saved(dotenv::OR_KEY_VAR, &key) {
            self.orkey.clear();
            self.has_orkey = true;
            self.say("OpenRouter key saved", true);
        } else {
            self.say("Couldn't save the key", false);
        }
    }

    fn save_key(&mut self, bus: &crate::bus::Bus) {
        let key: String = self.key.text().chars().filter(|c| !c.is_whitespace()).collect();
        if key.len() < 20 {
            self.say("That doesn't look like a Gemini API key", false);
        } else if dotenv::set_saved(gemini::KEY_VAR, &key) {
            self.key.clear();
            self.has_key = true;
            bus.to_module("gemini", gemini::KeyChanged);
            self.say("Key saved", true);
        } else {
            self.say("Couldn't save the key", false);
        }
    }
}

/// A colour of this hue (degrees), for the swatch beside a tint slider.
fn hue_dot(h: f32) -> Color {
    let h6 = h.rem_euclid(360.0) / 60.0;
    let x = 1.0 - (h6 % 2.0 - 1.0).abs();
    let (r, g, b) = match h6 as i32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    Color::rgba(r, g, b, 1.0)
}

fn put(ui: &mut Ui, section: &str, key: &str, value: String) {
    ui.fx.save_config.push((section.to_string(), key.to_string(), value));
}

fn list_value(ids: &[String]) -> String {
    format!("[{}]", ids.iter().map(|s| toml_str(s)).collect::<Vec<_>>().join(", "))
}

/// "Order" grid for a list of items: each one is a capsule with ‹ › arrows to
/// move it earlier or later. `row` is the first row (its height is the row
/// height). Returns the new order when something moved.
fn order_row(ui: &mut Ui, row: Rect, ids: &[String], names: &[(&str, &str)], cols: usize) -> Option<Vec<String>> {
    if ids.len() < 2 {
        return None;
    }
    let gap = 8.0;
    let cols = cols.max(1);
    let w = (row.w - gap * (cols as f32 - 1.0)) / cols as f32;
    let mut result = None;
    for (i, id) in ids.iter().enumerate() {
        let r = Rect::new(row.x + (i % cols) as f32 * (w + gap), row.y + (i / cols) as f32 * (row.h + gap), w, row.h);
        ui.p.fill_rounded(r, r.h * 0.5, Color::white(0.07));
        let label = names.iter().find(|(k, _)| *k == id.as_str()).map(|(_, n)| *n).unwrap_or(id.as_str());
        ui.p.text(label, Rect::new(r.x + 28.0, r.y, r.w - 56.0, r.h), &TextStyle::new(12.0, TEXT).medium().center());
        for (dir, can) in [(-1i32, i > 0), (1i32, i + 1 < ids.len())] {
            let a = if dir < 0 {
                Rect::new(r.x + 3.0, r.y + 3.0, 24.0, r.h - 6.0)
            } else {
                Rect::new(r.right() - 27.0, r.y + 3.0, 24.0, r.h - 6.0)
            };
            let hover = can && ui.hovered(a);
            if hover {
                ui.hot = true;
                ui.p.fill_rounded(a, a.h * 0.5, Color::white(0.14));
            }
            let col = if can { TEXT } else { FAINT.with_a(0.4) };
            ui.p.text(if dir < 0 { "‹" } else { "›" }, a, &TextStyle::new(17.0, col).medium().center());
            if can && ui.clicked(a) {
                let mut next = ids.to_vec();
                let j = (i as i32 + dir) as usize;
                next.swap(i, j);
                result = Some(next);
            }
        }
    }
    result
}

/// The tab order to show: the saved order (known ids only), then anything missing.
fn tab_order(saved: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in saved {
        if TAB_CHOICES.iter().any(|(k, _)| *k == id.as_str()) && !out.contains(id) {
            out.push(id.clone());
        }
    }
    for (k, _) in TAB_CHOICES {
        if !out.iter().any(|o| o == k) {
            out.push(k.to_string());
        }
    }
    out
}

/// How many rows of the old Dock page sit on `page` (with half a row of room under the last), so a tab made of them
/// is always tall enough to show every one.
fn dock_rows(page: u8) -> f32 {
    DOCK_MAP.iter().filter(|e| e.0 == page).map(|e| e.1 as f32 + 1.5).fold(0.0, f32::max)
}

/// How many rows each tab holds (the page grows to fit, then scrolls once the window is full).
fn tab_rows(tab: usize) -> f32 {
    match tab {
        0 => 14.0,
        1 => 44.0,
        2 => 5.6,
        3 => 5.5,
        4 => 4.0,
        5 => 25.4,
        6 => 5.6,
        7 => 5.9,
        8 => 16.5,
        9 => 51.5 + LIQUID_ROWS,
        10 => 14.0,
        11 => 22.0,
        // (p635: the widgets, then the glass clock's own rows)
        12 => crate::desk::CHOICES.len() as f32 + 14.0,
        13 => 27.5,
        14 => dock_rows(2).max(5.5),
        15 => 5.5,
        16 => 14.5,
        _ => 25.0,
    }
}

/// p591: a row's place, a whole row or part of one (a gap of part of a row splits two groups).
trait RowIndex {
    fn at(self) -> f32;
}
impl RowIndex for usize {
    fn at(self) -> f32 {
        self as f32
    }
}
impl RowIndex for f64 {
    fn at(self) -> f32 {
        self as f32
    }
}

fn row_rect(body: Rect, i: impl RowIndex) -> Rect {
    Rect::new(body.x, body.y + i.at() * (ROW_H + ROW_GAP), body.w, ROW_H)
}

/// Where row `n` of the old Dock page goes: (tab, place on it). Tabs: 0 Dock, 1 Launcher, 2 Control Center, 3 Glass
/// (after the Glass tab's own rows), 4 Tint.
const DOCK_MAP: [(u8, u8); 80] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (0, 4),
    (0, 5),
    (4, 0),
    (0, 6),
    (0, 7),
    (0, 8),
    (0, 9),
    (1, 0),
    (4, 1),
    (1, 1),
    (1, 2),
    (1, 3),
    (0, 10),
    (1, 4),
    (2, 0),
    (4, 2),
    (1, 5),
    (1, 6),
    (0, 11),
    (0, 12),
    (1, 7),
    (1, 8),
    (1, 9),
    (1, 11),
    (1, 12),
    (3, 0),
    (1, 13),
    (1, 16),
    (1, 17),
    (1, 18),
    (3, 1),
    (3, 2),
    (1, 19),
    (1, 20),
    (1, 21),
    (3, 3),
    (3, 4),
    (1, 22),
    (0, 13),
    (2, 1),
    (1, 23),
    (1, 24),
    (3, 5),
    (3, 6),
    (4, 3),
    (4, 4),
    (3, 7),
    // (p623: "highlights follow the pointer" is gone: the light comes from above, always)
    (9, 0),
    (3, 8),
    (3, 9),
    (2, 2),
    (0, 14),
    (0, 15),
    (2, 3),
    (3, 10),
    (3, 11),
    (3, 12),
    (3, 13),
    (3, 14),
    (3, 15),
    (2, 4),
    (1, 25),
    (1, 26),
    (2, 5),
    (2, 6),
    (2, 7),
    (2, 8),
    // p556: glass that screenshots can see
    (3, 16),
    // p562: four blur sliders
    (2, 9),
    (2, 10),
    (2, 11),
    (2, 12),
    // p607: the results panel's own blur
    (2, 13),
    // p614: the results panel's black, right under its blur (the rows after it one further down)
    (1, 10),
    // p627: Siri's width and blur, right under the search bar's width (the rows after them two further down)
    (1, 14),
    (1, 15),
];

/// Row `n` of the old Dock page, on `page`: at its place there, or far off the page when it is on another tab.
fn dock_row(body: Rect, n: usize, page: u8) -> Rect {
    match DOCK_MAP.get(n) {
        Some(&(pg, k)) if pg == page => row_rect(body, k as usize + if page == 3 { 34 } else { 0 }),
        _ => Rect::new(-20000.0, -20000.0, body.w, ROW_H),
    }
}

fn label(ui: &mut Ui, row: Rect, text: &str) {
    label_in(ui, row, text, row.w * 0.5);
}

/// A row's words in the `room` its control leaves. An explanation in brackets goes on a small second line, so nothing
/// is cut off: "Dynamic Island (floating, instead of the notch)".
fn label_in(ui: &mut Ui, row: Rect, text: &str, room: f32) {
    // p590: every row sits in a rounded group, as in Apple's System Settings (drawn under the rows)
    sys_pages::group_row(row);
    let st = TextStyle::new(13.0, TEXT);
    let x = row.x + 10.0;
    let two = text
        .strip_suffix(')')
        .and_then(|t| t.split_once(" ("))
        .filter(|(_, note)| note.len() > 14 || ui.p.measure(text, &st).0 > room);
    let Some((name, note)) = two else {
        ui.p.text(text, Rect::new(x, row.y, room, row.h), &st);
        return;
    };
    let mut note = note.to_string();
    if let Some(first) = note.get(..1) {
        let up = first.to_uppercase();
        note.replace_range(..1, &up);
    }
    ui.p.text(name, Rect::new(x, row.y + 2.0, room, 18.0), &st);
    ui.p.text(&note, Rect::new(x, row.y + 18.0, room, 15.0), &TextStyle::new(11.0, FAINT));
}

/// A push button of the window's one kind (see `sys_pages::button`), in the middle of `r`'s height. Grey words in
/// `style` (`FAINT`) mean it can't be pressed now; a blue `style` is the one thing going on.
fn push(ui: &mut Ui, r: Rect, text: &str, icon: Option<Icon>, style: ButtonStyle) -> bool {
    let b = Rect::new(r.x, r.cy() - 12.0, r.w, 24.0);
    sys_pages::button_of(ui, b, text, icon, style.fg != FAINT, style.bg.b > style.bg.r + 0.2)
}

/// A text box of the window's one kind, in the middle of `r`'s height, with a blue ring while it is typed in.
fn field_box(ui: &mut Ui, f: &mut TextField, r: Rect, hint: &str, focused: bool) -> bool {
    let b = Rect::new(r.x, r.cy() - 12.0, r.w, 24.0);
    // (no caret, and nothing to draw for it, while the window is behind others)
    let focused = focused && ACTIVE.with(|a| a.get());
    // (p606: the ring round it is the field's own now)
    f.draw_round(ui, b, hint, ring(), focused, 6.0)
}

fn label_row(ui: &mut Ui, row: Rect, text: &str) {
    label(ui, row, text);
}

fn toggle_row(ui: &mut Ui, row: Rect, text: &str, on: bool, section: &str, key: &str) {
    label_in(ui, row, text, row.w - 80.0);
    let sw = Rect::new(row.right() - 46.0, row.y, 36.0, row.h);
    let accent = ui.accent;
    if switch(ui, sw, on, accent) {
        put(ui, section, key, (!on).to_string());
    }
}

#[allow(clippy::too_many_arguments)]
fn slider_row(
    ui: &mut Ui,
    row: Rect,
    text: &str,
    val: f32,
    (lo, hi): (f32, f32),
    shown: String,
    section: &str,
    key: &str,
) {
    label_in(ui, row, text, row.w - 54.0 - 176.0 - 20.0);
    let sl = Rect::new(row.right() - 54.0 - 176.0, row.cy() - 12.0, 164.0, 24.0);
    let frac = ((val - lo) / (hi - lo)).clamp(0.0, 1.0);
    // (the number follows the knob while it is moved)
    let now = slider_shown(ui, sl, frac);
    let shown = if (now - frac).abs() > 0.004 { number_like(&shown, val, lo + now * (hi - lo), hi) } else { shown };
    ui.p.text(
        &shown,
        Rect::new(row.right() - 62.0, row.y, 52.0, row.h),
        &TextStyle::new(12.0, palette::TEXT_DIM).right(),
    );
    let accent = ui.accent;
    if let Some(f) = slider(ui, sl, frac, accent) {
        put(ui, section, key, format!("{:.2}", lo + f * (hi - lo)));
    }
}

/// p622: Apple's Liquid Glass slider: from clear to tinted, a clear and a filled piece of glass at its ends, a dot under both ends and
/// the middle. The glass follows the knob while it is dragged; the setting is written once it is let go.
fn liquid_row(ui: &mut Ui, row: Rect, val: f32) {
    label_in(ui, row, "Liquid Glass (clear to tinted: the tint and the blur grow together, as Apple's)", row.w - 270.0);
    let sl = Rect::new(row.right() - 238.0, row.cy() - 14.0, 202.0, 24.0);
    for (x, full) in [(sl.x - 8.0, false), (sl.right() + 8.0, true)] {
        // (two pieces of glass, the front one over the back one)
        let (back, front) =
            (Rect::new(x - 7.0, sl.cy() - 6.0, 11.0, 8.0), Rect::new(x - 4.0, sl.cy() - 3.0, 11.0, 8.0));
        if full {
            ui.p.fill_rounded(back, 2.5, Color::white(0.34));
            ui.p.fill_rounded(front, 2.5, Color::white(0.62));
        } else {
            ui.p.stroke_rounded(back, 2.5, 1.0, Color::white(0.40));
            ui.p.stroke_rounded(front, 2.5, 1.0, Color::white(0.62));
        }
    }
    for v in [0.0, 0.5, 1.0] {
        ui.p.fill_circle(super::widgets::slider_x(sl, v), sl.cy() + 8.0, 1.0, Color::white(0.42));
    }
    let v = val.clamp(0.0, 1.0);
    let now = slider_shown(ui, sl, v);
    if super::widgets::slider_held(ui, sl) {
        crate::glasscap::set_tinted(now);
    }
    let accent = ui.accent;
    if let Some(f) = slider(ui, sl, v, accent) {
        crate::glasscap::set_tinted(f);
        put(ui, "launcher", "glass_tinted", format!("{f:.2}"));
    }
}

/// `now` written the way `shown` writes `val` ("85%" for 0.85, "1.4\u{d7}", "+120"): as many decimals, the same unit.
fn number_like(shown: &str, val: f32, now: f32, hi: f32) -> String {
    let sign = shown.starts_with('+');
    let digits = shown.trim_start_matches('+');
    let end = digits.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(digits.len());
    let (num, unit) = digits.split_at(end);
    let Ok(n) = num.parse::<f32>() else {
        // ("Default", "Everywhere": a word in place of a number)
        return if hi <= 1.0 { format!("{:.0}%", now * 100.0) } else { format!("{now:.1}") };
    };
    let decimals = num.split_once('.').map_or(0, |(_, d)| d.len());
    let guess = if unit == "%" { 100.0 } else { 1.0 };
    let ratio = if val.abs() > 0.02 { n / val } else { guess };
    // (a hundredth or a five-hundredth: how the settings write their percentages)
    let times = [1.0f32, 100.0, 500.0]
        .into_iter()
        .min_by(|a, b| (a / ratio).ln().abs().total_cmp(&(b / ratio).ln().abs()))
        .filter(|_| ratio > 0.0)
        .unwrap_or(guess);
    let v = now * times;
    if sign {
        format!("{v:+.decimals$}{unit}")
    } else {
        format!("{v:.decimals$}{unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::{dock_rows, number_like, tab_rows, DOCK_MAP};

    #[test]
    fn no_two_settings_lie_on_the_same_row() {
        let mut seen = std::collections::HashSet::new();
        assert!(DOCK_MAP.iter().all(|e| seen.insert(*e)));
        // (and the Launcher page is tall enough for all of its own)
        assert!(tab_rows(13) >= dock_rows(1) - 0.51, "{} for {}", tab_rows(13), dock_rows(1));
    }

    #[test]
    fn numbers_follow_the_knob() {
        assert_eq!(number_like("85%", 0.85, 0.5, 1.0), "50%");
        assert_eq!(number_like("50%", 0.1, 0.2, 0.2), "100%");
        assert_eq!(number_like("0%", 0.0, 0.3, 1.0), "30%");
        assert_eq!(number_like("1.4\u{d7}", 1.4, 2.0, 2.5), "2.0\u{d7}");
        assert_eq!(number_like("+0", 0.0, 120.0, 800.0), "+120");
        assert_eq!(number_like("-40", -40.0, 12.0, 800.0), "12");
        assert_eq!(number_like("Default", 0.0, 0.4, 1.0), "40%");
    }
}

impl Module for Settings {
    fn id(&self) -> ModuleId {
        ID
    }
    fn title(&self) -> &str {
        "Settings"
    }
    fn icon(&self) -> Icon {
        Icon::Settings
    }

    fn start(&mut self, cx: &mut Cx) {
        self.hwnd = cx.hwnd;
        self.cfg = cx.cfg.clone();
        self.has_key = dotenv::get_saved_first(gemini::KEY_VAR).is_some();
        self.has_gkey = dotenv::get_saved_first(crate::sys::stt::KEY_VAR).is_some();
        self.has_tkey = dotenv::get_saved_first("TAVILY_API_KEY").is_some();
        self.has_cfkey = dotenv::get_saved_first(dotenv::CF_TOKEN_VAR).is_some();
        self.has_orkey = dotenv::get_saved_first(dotenv::OR_KEY_VAR).is_some();
        self.sync_fields();
    }

    fn on_system(&mut self, ev: &SystemEvent, cx: &mut Cx) {
        match ev {
            // (a widget's menu asks for the Widgets page)
            SystemEvent::Command { verb, args } if verb == "settings_page" => {
                self.pending_go = args.first().and_then(|a| a.parse().ok());
                cx.fx.redraw = true;
            }
            SystemEvent::ConfigReloaded => {
                self.cfg = cx.cfg.clone();
                self.sync_fields();
                cx.fx.redraw = true;
            }
            SystemEvent::Expanded(false) => {
                self.focus = Focus::None;
                if self.recording {
                    self.recording = false;
                    crate::lowkeys::cancel_capture();
                }
            }
            // the keys were recorded: draw again, the page picks them up
            SystemEvent::Hotkey(id) if *id == crate::lowkeys::CAPTURE_ID => cx.fx.redraw = true,
            _ => {}
        }
    }

    fn on_message(&mut self, msg: Box<dyn Any + Send>, cx: &mut Cx) {
        let Ok(m) = msg.downcast::<updater::Msg>() else { return };
        self.update = match *m {
            updater::Msg::UpToDate => Update::UpToDate,
            updater::Msg::Available { tag, installer, page, notes } => {
                Update::Available { tag, installer, page, notes }
            }
            updater::Msg::Installing => Update::Installing,
            updater::Msg::Failed(why) => Update::Failed(why),
        };
        cx.fx.redraw = true;
    }

    fn has_page(&self) -> bool {
        true
    }

    fn wants_keyboard(&self) -> bool {
        self.focus != Focus::None
    }

    fn page_height(&self, _w: f32) -> f32 {
        TAB_H * 2.0 + 16.0 + tab_rows(self.tab) * (ROW_H + ROW_GAP) + FOOT_H
    }

    fn on_key(&mut self, key: Key, cx: &mut Cx) {
        self.typed = true;
        let enter = match self.focus {
            Focus::City => self.city.key(key, self.hwnd),
            Focus::Name => self.name.key(key, self.hwnd),
            Focus::Key => self.key.key(key, self.hwnd),
            Focus::Model => self.model.key(key, self.hwnd),
            Focus::GKey => self.gkey.key(key, self.hwnd),
            Focus::TKey => self.tkey.key(key, self.hwnd),
            Focus::CfKey => self.cfkey.key(key, self.hwnd),
            Focus::OrKey => self.orkey.key(key, self.hwnd),
            Focus::OrModel => self.ormodel.key(key, self.hwnd),
            Focus::GModel => self.gmodel.key(key, self.hwnd),
            Focus::ComboFind => self.combo_find.key(key, self.hwnd),
            Focus::ComboTarget => self.combo_target.key(key, self.hwnd),
            Focus::Find => {
                let e = self.find.key(key, self.hwnd);
                cx.fx.redraw = true;
                e
            }
            Focus::SysText => {
                let e = self.sysf.key(key, self.hwnd);
                cx.fx.redraw = true;
                e
            }
            Focus::SysPw => {
                let e = self.syspw.key(key, self.hwnd);
                cx.fx.redraw = true;
                e
            }
            Focus::None => false,
        };
        if enter && self.focus == Focus::Find {
            // p590: Enter in the sidebar's search opens the first page it found
            if let Some(p) = self.find_enter() {
                self.pending_go = Some(p);
            }
            cx.fx.keyboard_focus = Some(false);
            self.focus = Focus::None;
            cx.fx.redraw = true;
            return;
        }
        if enter && matches!(self.focus, Focus::SysText | Focus::SysPw) {
            // p591: the page acts on it at its next drawing (joins the network, saves the name…)
            self.sys_enter = true;
            cx.fx.keyboard_focus = Some(false);
            self.focus = Focus::None;
            cx.fx.redraw = true;
            return;
        }
        if enter && self.focus == Focus::ComboTarget {
            if let Some(list) = self.add_combo() {
                cx.fx.save_config.push(("combos".into(), "items".into(), list_value(&list)));
            }
            cx.fx.keyboard_focus = Some(false);
            self.focus = Focus::None;
            cx.fx.layout_changed = true;
            return;
        }
        if enter {
            match self.focus {
                Focus::City => {
                    let v = self.city.text().trim().to_string();
                    cx.fx.save_config.push(("weather".into(), "city".into(), toml_str(&v)));
                    self.say("City saved", true);
                }
                Focus::Name => {
                    let v = self.name.text().trim().to_string();
                    cx.fx.save_config.push(("greeting".into(), "name".into(), toml_str(&v)));
                    self.say("Name saved", true);
                }
                Focus::Key => self.save_key(cx.bus),
                Focus::Model => {
                    let v = self.model.text().trim().to_string();
                    if !v.is_empty() {
                        cx.fx.save_config.push(("gemini".into(), "model".into(), toml_str(&v)));
                        self.say("Model saved", true);
                    }
                }
                Focus::GKey => self.save_gkey(),
                Focus::TKey => self.save_tkey(),
                Focus::CfKey => self.save_cfkey(),
                Focus::OrKey => self.save_orkey(),
                Focus::OrModel => {
                    let v = self.ormodel.text().trim().to_string();
                    if !v.is_empty() {
                        cx.fx.save_config.push(("gemini".into(), "or_model".into(), toml_str(&v)));
                        self.say("Paid model saved", true);
                    }
                }
                Focus::GModel => {
                    let v = self.gmodel.text().trim().to_string();
                    if !v.is_empty() {
                        cx.fx.save_config.push(("gemini".into(), "groq_model".into(), toml_str(&v)));
                        self.say("Groq model saved", true);
                    }
                }
                Focus::None | Focus::ComboTarget | Focus::ComboFind | Focus::Find | Focus::SysText | Focus::SysPw => {}
            }
            cx.fx.keyboard_focus = Some(false);
            self.focus = Focus::None;
        }
        cx.fx.layout_changed = true;
    }

    fn draw_page(&mut self, ui: &mut Ui, r: Rect) {
        // p590: laid out like Apple's System Settings (see settings_sys.rs)
        if let Some(p) = self.pending_go.take() {
            self.go(ui, p, true);
        }
        self.asked(ui);
        if ui.input.down.is_some() || ui.input.click.is_some() {
            // the pointer is used: the ring goes, and Tab goes on from what was clicked
            self.kb_show = false;
            if let Some((_, (x, y))) = ui.input.click {
                // (beside every control: the page, so the arrows scroll it)
                let on = self.stops.iter().rev().find(|(_, s)| s.r.contains(x, y)).map(|(id, _)| *id);
                self.kb = on.or(Some((Part::Page, 0, 0)));
            }
        }
        // (a control pressed with the keyboard is clicked in its middle, so it does just what a click does)
        let at = self.navigate(ui);
        let made = Input { mouse: at, click: at.map(|p| (p, p)), ..Default::default() };
        if at.is_some() {
            ui.animate();
        }
        crate::ui::stops_begin();
        let mut inner = Ui {
            p: &mut *ui.p,
            input: if at.is_some() { &made } else { ui.input },
            fx: &mut *ui.fx,
            cfg: ui.cfg,
            bus: ui.bus,
            now: ui.now,
            accent: ui.accent,
            hot: ui.hot,
            interactive: ui.interactive || at.is_some(),
        };
        self.mac_page(&mut inner, r);
        ui.hot = inner.hot;
        crate::ui::stops_take(false);
    }
}

/// The keyboard: Tab and Shift+Tab go round the search field, the list of pages, back and forward and the page's
/// controls; the arrows move in the list, along a slider or a choice; Space or Enter presses.
impl Settings {
    fn navigate(&mut self, ui: &mut Ui) -> Option<(f32, f32)> {
        let typed = std::mem::take(&mut self.typed);
        let navs = NAVS.with(|v| std::mem::take(&mut *v.borrow_mut()));
        if self.recording {
            // (the keys are being recorded for a shortcut)
            return None;
        }
        let slides = |n: &Nav| matches!(n, Nav::Left | Nav::Right | Nav::Home | Nav::End);
        if let (Some((_, act)), false) = (self.act, navs.is_empty()) {
            // the last key's press still waits to be carried out: that first, then these (a slider's own keys go on
            // moving it)
            if !matches!(act, Act::Slide(_)) || navs.iter().any(|n| !slides(n)) {
                self.slide_t0 = None;
                NAVS.with(|v| drop(v.borrow_mut().splice(0..0, navs)));
                ui.animate();
                return self.fire(ui);
            }
        }
        let mut navs = navs.into_iter();
        while let Some(n) = navs.next() {
            let text = typed || self.focus != Focus::None;
            match n {
                Nav::Back => self.step(ui, -1),
                Nav::Forward => self.step(ui, 1),
                Nav::Find => {
                    self.focus = Focus::Find;
                    self.find.key(Key::SelectAll, self.hwnd);
                    self.kb = Some((Part::Search, 0, 0));
                }
                Nav::Undo if !text => self.undo_now(ui),
                Nav::Undo => {}
                Nav::Esc => self.escape(),
                Nav::PageUp => self.scroll -= self.view_h - 40.0,
                Nav::PageDown => self.scroll += self.view_h - 40.0,
                Nav::Next { back } => self.tab_on(back, false),
                Nav::Down if self.focus == Focus::Find => {
                    // from the search field into what it found
                    self.focus = Focus::None;
                    self.in_list(ui, Nav::Home);
                }
                _ if text => {}
                Nav::Press => {
                    if let Some((id, s)) = self.on_stop() {
                        if s.kind == StopKind::Press && id.0 != Part::List {
                            self.set_act(id, Act::Press);
                        }
                    }
                }
                Nav::Left | Nav::Right => self.sideways(n),
                Nav::Up | Nav::Down | Nav::Home | Nav::End => match self.on_stop() {
                    Some((_, s)) if matches!(s.kind, StopKind::Slide(_)) && slides(&n) => self.sideways(n),
                    Some((id, _)) if id.0 != Part::List => match n {
                        Nav::Home => self.scroll = 0.0,
                        Nav::End => self.scroll = self.content_h,
                        _ => self.tab_on(n == Nav::Up, true),
                    },
                    // (nothing has the ring: the arrows go to what was clicked last, the list or the page)
                    _ if self.kb.is_some_and(|id| id.0 != Part::List) => match n {
                        Nav::Home => self.scroll = 0.0,
                        Nav::End => self.scroll = self.content_h,
                        Nav::Up => self.scroll -= ROW_H + ROW_GAP,
                        _ => self.scroll += ROW_H + ROW_GAP,
                    },
                    _ => self.in_list(ui, n),
                },
            }
            if self.act.is_some() && navs.len() > 0 {
                NAVS.with(|v| v.borrow_mut().extend(navs));
                ui.animate();
                break;
            }
        }
        self.fire(ui)
    }

    /// The control the keyboard is on, if it is still there.
    fn on_stop(&self) -> Option<(StopId, Stop)> {
        let id = self.kb.filter(|_| self.kb_show)?;
        self.stops.iter().find(|(i, _)| *i == id).copied()
    }

    fn set_act(&mut self, id: StopId, act: Act) {
        self.act = Some((id, act));
        self.act_at = None;
        self.act_t0 = Instant::now();
    }

    /// Tab: on to the next control (`row`: the first one of another row, for the up and down arrows).
    fn tab_on(&mut self, back: bool, row: bool) {
        if self.stops.is_empty() {
            return;
        }
        let n = self.stops.len();
        let was = self.kb.and_then(|id| self.stops.iter().position(|(i, _)| *i == id));
        let mut i = match (was, self.kb) {
            (Some(i), _) if back => (i + n - 1) % n,
            (Some(i), _) => (i + 1) % n,
            // (it went away: the one nearest to where it was)
            (None, Some(id)) => self
                .stops
                .iter()
                .position(|(s, _)| s.0 == id.0 && (s.2, s.1) >= (id.2, id.1))
                .unwrap_or(if back { n - 1 } else { 0 }),
            (None, None) => {
                if back {
                    n - 1
                } else {
                    0
                }
            }
        };
        if let (true, Some(w)) = (row, was) {
            let (part, _, y) = self.stops[w].0;
            let same = |k: usize| self.stops[k].0 .0 == part && (self.stops[k].0 .2 - y).abs() < 9;
            while same(i) && i != w {
                i = if back { (i + n - 1) % n } else { (i + 1) % n };
            }
        }
        let (id, s) = self.stops[i];
        self.focus = Focus::None;
        self.kb = Some(id);
        self.kb_show = true;
        match id.0 {
            Part::Search => self.focus = Focus::Find,
            Part::List => self.side_show = true,
            Part::Head => {}
            Part::Page => {
                self.reveal(id, s.r.h);
                if s.kind == StopKind::Text {
                    // (a box is typed in as soon as the keyboard is on it)
                    self.set_act(id, Act::Press);
                }
            }
        }
    }

    /// Scroll the page so this control shows.
    fn reveal(&mut self, id: StopId, h: f32) {
        let y = id.2 as f32;
        if y < 60.0 {
            self.scroll = 0.0;
        } else if y - 16.0 < self.scroll {
            self.scroll = y - 16.0;
        } else if y + h + 16.0 > self.scroll + self.view_h {
            self.scroll = y + h + 16.0 - self.view_h;
        }
    }

    /// The arrows on the control the keyboard is on.
    fn sideways(&mut self, n: Nav) {
        let Some((id, s)) = self.on_stop() else { return };
        let on = matches!(n, Nav::Right | Nav::End);
        match s.kind {
            StopKind::Slide(v) => {
                let v = match n {
                    Nav::Home => 0.0,
                    Nav::End => 1.0,
                    _ => (v + if on { 0.05 } else { -0.05 }).clamp(0.0, 1.0),
                };
                super::widgets::hold_value(crate::ui::rect_key(s.r, "slider-hold"), v);
                self.set_act(id, Act::Slide(v));
                self.slide_t0 = Some(Instant::now());
            }
            StopKind::Pick(n, sel) => {
                let i = match sel {
                    Some(i) if on => (i + 1).min(n.saturating_sub(1)),
                    Some(i) => i.saturating_sub(1),
                    None => 0,
                };
                if Some(i) != sel {
                    self.set_act(id, Act::Pick(i, n.max(1)));
                }
            }
            _ if id.0 != Part::List => self.tab_on(!on, false),
            _ => {}
        }
    }

    /// The arrows in the list of pages: the next page opens at once.
    fn in_list(&mut self, ui: &mut Ui, n: Nav) {
        self.kb = Some((Part::List, 0, 0));
        self.kb_show = true;
        self.side_show = true;
        let v = &self.side_pages;
        let Some(last) = v.len().checked_sub(1) else { return };
        let now = v.iter().position(|&p| p == sys_pages::parent(self.tab));
        let i = match (n, now) {
            (Nav::End, _) => last,
            (Nav::Up, Some(i)) => i.saturating_sub(1),
            (Nav::Down, Some(i)) => (i + 1).min(last),
            _ => 0,
        };
        let page = v[i];
        self.go(ui, page, true);
    }

    /// Esc: closes the menu of apps, else empties the search field, else leaves the box being typed in (what was
    /// typed and not saved goes back to what is saved).
    fn escape(&mut self) {
        if self.picker {
            self.picker = false;
            self.radial_slot = None;
            self.focus = Focus::None;
        } else if self.focus == Focus::Find && !self.find.is_empty() {
            self.find.clear();
        } else if self.focus != Focus::None {
            self.focus = Focus::None;
            self.syspw.clear();
            self.sync_fields();
        } else {
            self.kb_show = false;
        }
    }

    /// Where to click for what the keyboard asked, once that control has stopped moving under the page's scrolling.
    fn fire(&mut self, ui: &mut Ui) -> Option<(f32, f32)> {
        let (id, act) = self.act?;
        if self.slide_t0.is_some_and(|t| t.elapsed().as_secs_f32() < 0.25) {
            ui.animate_slow();
            return None;
        }
        let stop = self.stops.iter().find(|(i, _)| *i == id).map(|(_, s)| *s);
        let Some(s) = stop.filter(|_| self.act_t0.elapsed().as_secs_f32() < 2.0) else {
            self.act = None;
            self.slide_t0 = None;
            return None;
        };
        let was = self.act_at.replace(s.r);
        if was.is_none_or(|w| (w.x - s.r.x).abs() + (w.y - s.r.y).abs() > 0.5) {
            ui.animate();
            return None;
        }
        self.act = None;
        self.slide_t0 = None;
        let x = match act {
            Act::Press => s.r.cx(),
            Act::Pick(i, n) => s.r.x + s.r.w * (i as f32 + 0.5) / n as f32,
            Act::Slide(v) => super::widgets::slider_x(s.r, v),
        };
        Some((x, s.r.cy()))
    }

    /// A page back or forward.
    fn step(&mut self, ui: &mut Ui, dir: i32) {
        let to = self.hpos as i32 + dir;
        if to < 0 || to as usize >= self.hist.len() {
            return;
        }
        self.hpos = to as usize;
        let page = self.hist[self.hpos];
        self.go(ui, page, false);
    }
}

impl Settings {
    /// One of Dynamic Notch's own pages.
    fn old_page(&mut self, ui: &mut Ui, body: Rect) {
        match self.tab {
            0 => self.general(ui, body),
            1 => self.look(ui, body),
            2 => self.home(ui, body),
            3 => self.modules(ui, body),
            4 => self.weather(ui, body),
            5 => self.gemini(ui, body),
            6 => self.notch(ui, body),
            7 => self.tabs(ui, body),
            8 => self.dock(ui, body, 0),
            9 => {
                // (p622: first of all Apple's own slider, a group of its own)
                liquid_row(ui, row_rect(body, 0), self.cfg.launcher.glass_tinted);
                let below = Rect::new(body.x, body.y + LIQUID_ROWS * (ROW_H + ROW_GAP), body.w, body.h);
                self.glass(ui, below);
                self.dock(ui, below, 3);
            }
            13 => self.dock(ui, body, 1),
            14 => self.dock(ui, body, 2),
            15 => self.dock(ui, body, 4),
            10 => self.combos(ui, body),
            11 => self.radial(ui, body),
            16 => self.droppy(ui, body),
            _ => self.desk_tab(ui, body),
        }
    }
}

impl Settings {
    fn general(&mut self, ui: &mut Ui, body: Rect) {
        let g = self.cfg.general.clone();
        let accent = ui.accent;
        toggle_row(
            ui,
            row_rect(body, 0),
            "Open when I hover the notch",
            g.expand_on_hover,
            "general",
            "expand_on_hover",
        );
        toggle_row(
            ui,
            row_rect(body, 1),
            "Hide for fullscreen apps",
            g.hide_in_fullscreen,
            "general",
            "hide_in_fullscreen",
        );
        toggle_row(ui, row_rect(body, 10), "Show bubbles beside the notch", g.bubbles, "general", "bubbles");
        toggle_row(ui, row_rect(body, 11), "Quiet sound with bubbles", g.bubble_sounds, "general", "bubble_sounds");
        toggle_row(ui, row_rect(body, 12), "Round dial for volume and brightness", g.hud_ring, "general", "hud_ring");
        toggle_row(ui, row_rect(body, 13), "Round dials fill clockwise", g.hud_clockwise, "general", "hud_clockwise");
        toggle_row(ui, row_rect(body, 2), "Start with Windows", g.start_with_windows, "general", "start_with_windows");

        let row = row_rect(body, 3);
        label(ui, row, "When idle");
        let sel = ["notch", "pill", "hidden"].iter().position(|s| *s == g.idle_style);
        let seg = Rect::new(row.right() - 234.0, row.y + 3.0, 224.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Notch", "Pill", "Hidden"], sel, accent) {
            put(ui, "general", "idle_style", toml_str(["notch", "pill", "hidden"][i]));
        }

        let row = row_rect(body, 4);
        label(ui, row, "Show on");
        let sel = match g.monitor.as_str() {
            "primary" => Some(0),
            "active" => Some(1),
            _ => None,
        };
        let seg = Rect::new(row.right() - 234.0, row.y + 3.0, 224.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Main screen", "Active window"], sel, accent) {
            put(ui, "general", "monitor", toml_str(["primary", "active"][i]));
        }

        toggle_row(ui, row_rect(body, 5), "Greet me when I unlock", self.cfg.modules.greeting, "modules", "greeting");

        // the name the unlock animation says hello to
        let row = row_rect(body, 6);
        label(ui, row, "Say hello to");
        let save = Rect::new(row.right() - 74.0, row.y + 2.0, 64.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 190.0, row.y + 2.0, 190.0, row.h - 4.0);
        if field_box(ui, &mut self.name, field, "Your name", self.focus == Focus::Name) {
            self.focus = Focus::Name;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, save, "Save", None, ButtonStyle::inverted()) {
            let v = self.name.text().trim().to_string();
            put(ui, "greeting", "name", toml_str(&v));
            self.say("Name saved", true);
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        // the handwriting the unlock hello is written in
        let row = row_rect(body, 7);
        label(ui, row, "Hello font");
        let cur = self.cfg.greeting.font_name();
        let sel = if cur == "Yellowtail" {
            Some(0)
        } else if cur == "Script Regular" {
            Some(1)
        } else {
            None
        };
        let seg = Rect::new(row.right() - 234.0, row.y + 3.0, 224.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Yellowtail", "Script Regular"], sel, accent) {
            put(ui, "greeting", "font", toml_str(["Yellowtail", "Script Regular"][i]));
        }

        let row = row_rect(body, 8);
        let w = (row.w - 16.0) / 3.0;
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        let b = |k: f32| Rect::new(row.x + k * (w + 8.0), row.y + 2.0, w, row.h - 4.0);
        if push(ui, b(0.0), "Edit config file", Some(Icon::File), style) {
            let path = config::config_path();
            if !path.exists() {
                let _ = std::fs::write(&path, config::DEFAULT_TEMPLATE);
            }
            shell_open(&path.to_string_lossy());
        }
        if push(ui, b(1.0), "Open data folder", Some(Icon::Folder), style) {
            shell_open(&app_dir().to_string_lossy());
        }
        if push(ui, b(2.0), "Reset home", Some(Icon::Refresh), style) {
            let d = crate::config::HomeCfg::default();
            let old = list_value(&self.cfg.home.widgets);
            put(ui, "home", "widgets", list_value(&d.widgets));
            self.say_undo("Home page reset", vec![("home".into(), "widgets".into(), old)]);
        }

        // updates: only ever checked when this button is pressed
        let row = row_rect(body, 9);
        label(ui, row, "Updates");
        let btn = Rect::new(row.right() - 152.0, row.y + 2.0, 142.0, row.h - 4.0);
        let (note, action) = match &self.update {
            Update::Idle => (format!("Version {}", updater::VERSION), "Check for updates".to_string()),
            Update::Checking => ("Looking…".to_string(), String::new()),
            Update::UpToDate => ("You're up to date".to_string(), "Check again".to_string()),
            Update::Available { tag, installer, notes, .. } => {
                let verb = if installer.is_some() { "Install" } else { "Open page" };
                // the first real line of the release notes: what's new
                let line = notes
                    .lines()
                    .map(|l| l.trim().trim_start_matches(['#', '-', '*', ' ']).trim())
                    .find(|l| !l.is_empty())
                    .unwrap_or("");
                let what = if line.is_empty() { format!("{tag} is available") } else { format!("{tag}: {line}") };
                (what, verb.to_string())
            }
            Update::Installing => ("Installing, the notch will restart".to_string(), String::new()),
            Update::Failed(why) => (why.clone(), "Try again".to_string()),
        };
        ui.p.text(
            &note,
            Rect::new(row.x + 90.0, row.y, (btn.x - row.x - 100.0).max(40.0), row.h),
            &TextStyle::new(11.5, palette::TEXT_DIM).right(),
        );
        if !action.is_empty() && push(ui, btn, &action, None, ButtonStyle::inverted()) {
            match &self.update {
                Update::Available { installer: Some(url), .. } => {
                    updater::install(url, ui.bus);
                    self.update = Update::Installing;
                }
                Update::Available { page, .. } => {
                    shell_open(page);
                }
                _ => {
                    updater::check(&self.cfg.update.repo, ui.bus);
                    self.update = Update::Checking;
                }
            }
        }
    }

    fn look(&mut self, ui: &mut Ui, body: Rect) {
        let a = self.cfg.appearance.clone();
        let accent = ui.accent;
        toggle_row(ui, row_rect(body, 0), "Frosted glass", a.blur, "appearance", "blur");
        toggle_row(ui, row_rect(body, 1), "Shadow", a.shadow, "appearance", "shadow");
        slider_row(
            ui,
            row_rect(body, 2),
            "Panel opacity",
            a.expanded_opacity,
            (0.4, 1.0),
            format!("{:.0}%", a.expanded_opacity * 100.0),
            "appearance",
            "expanded_opacity",
        );
        slider_row(
            ui,
            row_rect(body, 3),
            "Panel width",
            a.expanded_width,
            (520.0, 960.0),
            format!("{:.0}", a.expanded_width),
            "appearance",
            "expanded_width",
        );
        slider_row(
            ui,
            row_rect(body, 4),
            "Size",
            a.scale,
            (0.8, 1.5),
            format!("{:.0}%", a.scale * 100.0),
            "appearance",
            "scale",
        );
        slider_row(
            ui,
            row_rect(body, 5),
            "Bounce",
            a.bounce,
            (0.0, 1.0),
            format!("{:.0}%", a.bounce * 100.0),
            "appearance",
            "bounce",
        );
        slider_row(
            ui,
            row_rect(body, 6),
            "Animation speed",
            a.animation_speed,
            (0.5, 2.0),
            format!("{:.1}×", a.animation_speed),
            "appearance",
            "animation_speed",
        );

        let row = row_rect(body, 7);
        label(ui, row, "Accent color");
        let auto_sel = a.accent.eq_ignore_ascii_case("auto");
        let mut x = row.right() - 12.0 - 8.0 * 26.0 - 64.0;
        let auto = Rect::new(x, row.y + 4.0, 56.0, row.h - 8.0);
        let style = if auto_sel {
            ButtonStyle::inverted()
        } else {
            ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM)
        };
        if ui.pill_button(auto, "Auto", None, style) {
            put(ui, "appearance", "accent", toml_str("auto"));
        }
        x += 64.0;
        // (p635: the eight of a Mac, in its order and with its colours)
        let chosen = crate::gfx::accent_of(&a.accent);
        for (i, (_, hex, _)) in crate::gfx::ACCENTS.into_iter().enumerate() {
            let c = Color::hex(hex);
            let cr = Rect::new(x, row.cy() - 10.0, 20.0, 20.0);
            let value = format!("#{hex:06X}");
            let sel = chosen == Some(i);
            if ui.hovered(cr) {
                ui.hot = true;
            }
            ui.p.fill_circle(cr.cx(), cr.cy(), 8.0, c);
            if sel {
                ui.p.stroke_circle(cr.cx(), cr.cy(), 10.5, 1.8, Color::white(0.95));
            }
            if ui.clicked(cr) {
                put(ui, "appearance", "accent", toml_str(&value));
            }
            x += 26.0;
        }

        // overall look: Tuna, Alcove, Nothing or Droppy
        let row = row_rect(body, 8);
        label(ui, row, "Look");
        let sel = match a.look.trim().to_ascii_lowercase().as_str() {
            "alcove" => 1,
            "nothing" => 2,
            "droppy" => 3,
            _ => 0,
        };
        let seg = Rect::new(row.right() - 334.0, row.y + 3.0, 324.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Tuna", "Alcove", "Nothing", "Droppy"], Some(sel), accent) {
            put(ui, "appearance", "look", toml_str(["tuna", "alcove", "nothing", "droppy"][i]));
        }
        toggle_row(ui, row_rect(body, 9), "White beams (a hint of blue)", a.white_beams, "appearance", "white_beams");

        let row = row_rect(body, 10);
        label(ui, row, "Home clock");
        let sel = usize::from(a.clock_style.eq_ignore_ascii_case("flip"));
        let seg = Rect::new(row.right() - 234.0, row.y + 3.0, 224.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Rolling digits", "Flip clock"], Some(sel), accent) {
            put(ui, "appearance", "clock_style", toml_str(["roll", "flip"][i]));
        }
        toggle_row(
            ui,
            row_rect(body, 11),
            "Light animations (cached frames)",
            a.motion_cache,
            "appearance",
            "motion_cache",
        );
        toggle_row(
            ui,
            row_rect(body, 12),
            "Liquid glass: notch edge (bends what is behind)",
            a.glass_look,
            "appearance",
            "glass_look",
        );
        toggle_row(ui, row_rect(body, 13), "Live glass while media plays", a.glass_live, "appearance", "glass_live");
        slider_row(
            ui,
            row_rect(body, 14),
            "Max frame rate",
            a.max_fps,
            (30.0, 240.0),
            format!("{:.0}", a.max_fps),
            "appearance",
            "max_fps",
        );
        toggle_row(ui, row_rect(body, 15), "Lighter animations (less CPU)", a.lite_motion, "appearance", "lite_motion");
        toggle_row(ui, row_rect(body, 16), "Monochrome icons", a.mono_icons, "appearance", "mono_icons");
        toggle_row(
            ui,
            row_rect(body, 17),
            "Blur between pages (instead of sliding)",
            a.page_blur,
            "appearance",
            "page_blur",
        );
        // which launcher answers the hotkeys: Tuna's, the one inside the notch, or the Mac 27 look
        let row = row_rect(body, 18);
        label(ui, row, "Launcher");
        let sel = if self.cfg.launcher.mac27 { 2 } else { usize::from(self.cfg.launcher.alcove) };
        let seg = Rect::new(row.right() - 298.0, row.y + 3.0, 288.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Tuna", "Notch", "Mac 27"], Some(sel), accent) {
            put(ui, "launcher", "alcove", (i == 1).to_string());
            put(ui, "launcher", "mac27", (i == 2).to_string());
        }
        for (i, (name, val, key)) in [
            ("Page switch time (higher = slower)", a.page_time, "page_time"),
            ("Notch close time (higher = slower)", a.close_time, "close_time"),
            ("Notch open time (higher = slower)", a.open_time, "open_time"),
        ]
        .into_iter()
        .enumerate()
        {
            slider_row(ui, row_rect(body, 19 + i), name, val, (0.4, 2.5), format!("{val:.1}×"), "appearance", key);
        }
        slider_row(
            ui,
            row_rect(body, 22),
            "Page spring (0 = none)",
            a.page_spring,
            (0.0, 1.0),
            format!("{:.0}%", a.page_spring * 100.0),
            "appearance",
            "page_spring",
        );
        toggle_row(
            ui,
            row_rect(body, 23),
            "Dynamic Island (floating, instead of the notch)",
            a.island,
            "appearance",
            "island",
        );
        toggle_row(
            ui,
            row_rect(body, 24),
            "True Gaussian blur (off = quicker, rougher blur)",
            a.true_blur,
            "appearance",
            "true_blur",
        );
        toggle_row(
            ui,
            row_rect(body, 25),
            "Glass weather icons (off = plain line icons)",
            a.glass_icons,
            "appearance",
            "glass_icons",
        );
        toggle_row(ui, row_rect(body, 26), "Animated weather icons", a.animated_icons, "appearance", "animated_icons");
        toggle_row(
            ui,
            row_rect(body, 27),
            "Launcher as a floating island (the notch stays a notch)",
            self.cfg.launcher.island_style,
            "launcher",
            "island_style",
        );
        slider_row(
            ui,
            row_rect(body, 28),
            "Notch position: left / right (pixels)",
            a.offset_x,
            (-800.0, 800.0),
            format!("{:+.0}", a.offset_x),
            "appearance",
            "offset_x",
        );
        slider_row(
            ui,
            row_rect(body, 29),
            "Notch position: down from the top (island when above 0)",
            a.offset_y,
            (0.0, 400.0),
            format!("{:.0}", a.offset_y),
            "appearance",
            "offset_y",
        );
        toggle_row(
            ui,
            row_rect(body, 30),
            "Keep the notch on top of other windows",
            a.keep_on_top,
            "appearance",
            "keep_on_top",
        );
        let m = &self.cfg.menubar;
        toggle_row(ui, row_rect(body, 31), "Top bar (menu bar across the screen)", m.enabled, "menubar", "enabled");
        toggle_row(
            ui,
            row_rect(body, 32),
            "Top bar: hide until the pointer touches the top edge",
            m.auto_hide,
            "menubar",
            "auto_hide",
        );
        toggle_row(ui, row_rect(body, 33), "Top bar: 24-hour clock", m.clock_24h, "menubar", "clock_24h");
        toggle_row(
            ui,
            row_rect(body, 35),
            "Top bar: menus as frosted glass cards (off: plain panel)",
            m.glass_menus,
            "menubar",
            "glass_menus",
        );
        slider_row(
            ui,
            row_rect(body, 34),
            "Top bar: dark wash behind the words",
            m.opacity,
            (0.0, 0.9),
            format!("{:.0}%", m.opacity * 100.0),
            "menubar",
            "opacity",
        );
        slider_row(
            ui,
            row_rect(body, 36),
            "Top bar: card tint (low = clear frosted glass)",
            m.glass_blur,
            (0.0, 1.0),
            format!("{:.0}%", m.glass_blur * 100.0),
            "menubar",
            "glass_blur",
        );
        // hot corners: what each corner of the main screen does when the pointer rests in it
        let opts = ["Off", "Mission", "Desktop", "Alerts", "Lock", "Search"];
        let keys = ["off", "mission", "desktop", "notifications", "lock", "spotlight"];
        let acc = ui.accent;
        let corners = [
            ("Hot corner: top left", "corner_tl", m.corner_tl.clone()),
            ("Hot corner: top right", "corner_tr", m.corner_tr.clone()),
            ("Hot corner: bottom left", "corner_bl", m.corner_bl.clone()),
            ("Hot corner: bottom right", "corner_br", m.corner_br.clone()),
        ];
        for (n, (name, key, now)) in corners.into_iter().enumerate() {
            let row = row_rect(body, 37 + n);
            label(ui, row, name);
            let sel = keys.iter().position(|k| k.eq_ignore_ascii_case(now.trim()));
            let seg = Rect::new(row.right() - 394.0, row.y + 3.0, 384.0, row.h - 6.0);
            if let Some(i) = segmented(ui, seg, &opts, sel, acc) {
                put(ui, "menubar", key, toml_str(keys[i]));
            }
        }
        let round = self.cfg.general.round_screen;
        toggle_row(ui, row_rect(body, 41), "Round screen corners, like a MacBook", round, "general", "round_screen");
        let genie = self.cfg.dock.genie;
        toggle_row(ui, row_rect(body, 42), "Dock: genie effect when minimizing", genie, "dock", "genie");
        // (only with the genie: without it Windows does this by itself)
        if genie {
            let motion = self.cfg.dock.app_motion;
            toggle_row(
                ui,
                row_rect(body, 43),
                "Dock: animate apps as they open and close",
                motion,
                "dock",
                "app_motion",
            );
        }
    }

    fn home(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        let chosen = self.cfg.home.widgets.clone();
        ui.p.text(
            &format!("Pick up to {MAX_HOME} widgets for the home page. Use the arrows below to change their order."),
            Rect::new(body.x + 10.0, body.y, body.w - 20.0, 18.0),
            &TextStyle::new(12.0, palette::TEXT_DIM),
        );
        let cols = 4;
        let gap = 8.0;
        let cw = (body.w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = 36.0;
        let top = body.y + 26.0;
        for (i, (id, name)) in HOME_CHOICES.iter().enumerate() {
            let (cx, cy) = (i % cols, i / cols);
            let cr = Rect::new(body.x + cx as f32 * (cw + gap), top + cy as f32 * (ch + gap), cw, ch);
            let pos = chosen.iter().position(|w| w == *id);
            if chip(ui, cr, name, pos.is_some(), pos.map(|p| p + 1), accent) {
                let mut next = chosen.clone();
                match pos {
                    Some(p) => {
                        next.remove(p);
                    }
                    None if next.len() < MAX_HOME => next.push(id.to_string()),
                    None => {
                        self.say(&format!("Only {MAX_HOME} fit. Remove one first."), false);
                        continue;
                    }
                }
                put(ui, "home", "widgets", list_value(&next));
            }
        }
        // reorder what is chosen
        let oy = top + HOME_CHOICES.len().div_ceil(cols) as f32 * (ch + gap) + 6.0;
        if chosen.len() > 1 {
            ui.p.text("Order", Rect::new(body.x + 10.0, oy, 200.0, 16.0), &TextStyle::new(11.5, FAINT).semibold());
            if let Some(next) = order_row(ui, Rect::new(body.x, oy + 20.0, body.w, 32.0), &chosen, &HOME_CHOICES, 4) {
                put(ui, "home", "widgets", list_value(&next));
            }
        }
    }

    /// p636: the Droppy look's own page.
    fn droppy(&mut self, ui: &mut Ui, body: Rect) {
        use crate::droppy;
        let accent = ui.accent;
        let d = self.cfg.droppy.clone();
        let on = self.cfg.appearance.look.trim().eq_ignore_ascii_case("droppy");
        let row = row_rect(body, 0);
        label(ui, row, "Use the Droppy look");
        if switch(ui, Rect::new(row.right() - 46.0, row.y, 36.0, row.h), on, accent) {
            put(ui, "appearance", "look", toml_str(if on { "tuna" } else { "droppy" }));
        }
        let row = row_rect(body, 1);
        label(ui, row, "Shape");
        let seg = Rect::new(row.right() - 234.0, row.y + 3.0, 224.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Island", "Notch"], Some(usize::from(d.is_notch())), accent) {
            put(ui, "droppy", "shape", toml_str(["island", "notch"][i]));
        }
        let shown = format!("{:.0} %", d.size * 100.0);
        slider_row(ui, row_rect(body, 2), "Size", d.size, (0.8, 1.8), shown, "droppy", "size");
        let shown = format!("{:.0} %", d.glass * 100.0);
        slider_row(ui, row_rect(body, 3), "Clear glass at the bottom", d.glass, (0.0, 1.0), shown, "droppy", "glass");
        toggle_row(ui, row_rect(body, 4), "Page buttons under the open island", d.pages, "droppy", "pages");

        let cols = 4;
        let gap = 8.0;
        let cw = (body.w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = 36.0;
        let mut y = row_rect(body, 5).y + 6.0;
        let head = TextStyle::new(12.0, palette::TEXT_DIM);
        let lists: [(&str, &[(&str, &str)], &Vec<String>, usize, &str); 2] = [
            (
                "On the first page, side by side (one alone is drawn larger)",
                &droppy::HOME_CHOICES,
                &d.home,
                droppy::MOST_HOME,
                "home",
            ),
            ("More page buttons", &droppy::PAGES, &d.pins, droppy::MOST_PINS, "pins"),
        ];
        for (title, all, chosen, most, key) in lists {
            ui.p.text(title, Rect::new(body.x + 10.0, y, body.w - 20.0, 18.0), &head);
            y += 24.0;
            for (i, (id, name)) in all.iter().filter(|a| a.0 != "settings").enumerate() {
                let (cx, cy) = (i % cols, i / cols);
                let cr = Rect::new(body.x + cx as f32 * (cw + gap), y + cy as f32 * (ch + gap), cw, ch);
                let pos = chosen.iter().position(|w| w == *id);
                if chip(ui, cr, name, pos.is_some(), pos.map(|p| p + 1), accent) {
                    let mut next = chosen.clone();
                    match pos {
                        Some(p) => {
                            next.remove(p);
                        }
                        None if next.len() < most => next.push(id.to_string()),
                        None => {
                            self.say(&format!("Only {most} fit. Remove one first."), false);
                            continue;
                        }
                    }
                    put(ui, "droppy", key, list_value(&next));
                }
            }
            y += all.iter().filter(|a| a.0 != "settings").count().div_ceil(cols) as f32 * (ch + gap) + 8.0;
        }
    }

    fn modules(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        let cols = 4;
        let gap = 8.0;
        let cw = (body.w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = 36.0;
        for (i, (id, name)) in MODULE_CHOICES.iter().enumerate() {
            let (cx, cy) = (i % cols, i / cols);
            let cr = Rect::new(body.x + cx as f32 * (cw + gap), body.y + cy as f32 * (ch + gap), cw, ch);
            let on = self.cfg.modules.is_enabled(id);
            if chip(ui, cr, name, on, None, accent) {
                put(ui, "modules", id, (!on).to_string());
            }
        }
    }

    fn weather(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        let row = row_rect(body, 0);
        label(ui, row, "City");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        if field_box(ui, &mut self.city, field, "e.g. Berlin or Springfield, IL", self.focus == Focus::City) {
            self.focus = Focus::City;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, save, "Save", None, ButtonStyle::inverted()) {
            let v = self.city.text().trim().to_string();
            put(ui, "weather", "city", toml_str(&v));
            self.say("City saved", true);
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        let row = row_rect(body, 1);
        label(ui, row, "Units");
        let sel = if self.cfg.weather.units.eq_ignore_ascii_case("imperial") { 1 } else { 0 };
        let seg = Rect::new(row.right() - 234.0, row.y + 3.0, 224.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &["Metric °C", "Imperial °F"], Some(sel), accent) {
            put(ui, "weather", "units", toml_str(["metric", "imperial"][i]));
        }

        let row = row_rect(body, 2);
        ui.p.text(
            "Forecasts come from open-meteo.com. No account or key needed.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );
    }

    /// Settings -> Widgets: which desktop widgets are on and how big; an icon can be dragged onto the desktop.
    fn desk_tab(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        let mut specs = crate::desk::parse_items(&self.cfg.desk.items);
        if ui.input.down.is_none() {
            self.wdrag = false;
        }
        ui.p.text(
            "Switch a widget on and pick its size, or drag its icon onto the desktop. Right-click it there for more.",
            Rect::new(body.x + 10.0, body.y, body.w - 20.0, 18.0),
            &TextStyle::new(12.0, palette::TEXT_DIM),
        );
        let mut changed = false;
        for (i, (id, name, icon)) in crate::desk::CHOICES.iter().enumerate() {
            let row = row_rect(body, i + 1);
            let tile = Rect::new(row.x + 2.0, row.y + 2.0, row.h - 4.0, row.h - 4.0);
            let at = specs.iter().position(|s| s.id == *id);
            ui.p.fill_rounded(tile, 10.0, Color::white(if ui.hovered(tile) { 0.14 } else { 0.08 }));
            ui.p.icon(*icon, tile.inset(8.0), Color::white(0.92));
            ui.p.text(
                name,
                Rect::new(tile.right() + 12.0, row.y, 220.0, row.h),
                &TextStyle::new(13.0, Color::white(0.95)),
            );
            let sz = Rect::new(row.right() - 54.0 - 166.0, row.y + 4.0, 166.0, row.h - 8.0);
            let sel = at.map(|k| specs[k].size as usize);
            if let Some(k) = segmented(ui, sz, &["Small", "Medium", "Large"], sel, accent) {
                match at {
                    Some(a) => specs[a].size = k as u8,
                    None => specs.push(crate::desk::Spec {
                        id: id.to_string(),
                        size: k as u8,
                        x: crate::desk::AUTO,
                        y: crate::desk::AUTO,
                    }),
                }
                changed = true;
            }
            let sw = Rect::new(row.right() - 46.0, row.y, 36.0, row.h);
            if switch(ui, sw, at.is_some(), accent) {
                match at {
                    Some(a) => {
                        specs.remove(a);
                    }
                    None => specs.push(crate::desk::Spec {
                        id: id.to_string(),
                        size: 1,
                        x: crate::desk::AUTO,
                        y: crate::desk::AUTO,
                    }),
                }
                changed = true;
            }
            if !self.wdrag && ui.input.down.is_some_and(|d| tile.contains(d.0, d.1)) {
                self.wdrag = true;
                crate::desk::drag_from_icon(self.cfg.desk.items.clone(), id.to_string(), self.cfg.appearance.scale);
            }
        }
        let row = row_rect(body, crate::desk::CHOICES.len() + 1);
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(row.x, row.y + 2.0, 190.0, row.h - 4.0), "Reset positions", Some(Icon::Refresh), style) {
            for s in specs.iter_mut() {
                s.x = crate::desk::AUTO;
                s.y = crate::desk::AUTO;
            }
            let old = crate::desk::list_value(&crate::desk::parse_items(&self.cfg.desk.items));
            self.say_undo("Widget positions reset", vec![("desk".into(), "items".into(), old)]);
            changed = true;
        }
        if changed {
            put(ui, "desk", "items", crate::desk::list_value(&specs));
        }

        // the Glass clock's own look
        let d = &self.cfg.desk;
        let b = crate::desk::CHOICES.len() + 2;
        let row = row_rect(body, b);
        ui.p.text(
            "Glass clock: its own font, size, glass and colour",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(12.0, palette::TEXT_DIM).semibold(),
        );
        let row = row_rect(body, b + 1);
        label(ui, row, "Glass clock: font");
        let names: Vec<&str> = crate::desk::CLOCK_FONTS.iter().map(|f| f.1).collect();
        let sel = crate::desk::CLOCK_FONTS.iter().position(|f| f.0 == d.clock_font);
        let seg = Rect::new(row.right() - 10.0 - 420.0, row.y + 3.0, 420.0, row.h - 6.0);
        if let Some(i) = segmented(ui, seg, &names, sel, accent) {
            put(ui, "desk", "clock_font", toml_str(crate::desk::CLOCK_FONTS[i].0));
        }
        slider_row(
            ui,
            row_rect(body, b + 2),
            "Glass clock: digit weight (thin to bold)",
            d.clock_weight,
            (100.0, 800.0),
            format!("{:.0}", d.clock_weight),
            "desk",
            "clock_weight",
        );
        slider_row(
            ui,
            row_rect(body, b + 3),
            "Glass clock: size (on top of the size above)",
            d.clock_scale,
            (0.5, 2.0),
            format!("{:.0}%", d.clock_scale * 100.0),
            "desk",
            "clock_scale",
        );
        toggle_row(ui, row_rect(body, b + 4), "Glass clock: 24-hour time", d.clock_24h, "desk", "clock_24h");
        toggle_row(ui, row_rect(body, b + 5), "Glass clock: show the date", d.clock_date, "desk", "clock_date");
        toggle_row(
            ui,
            row_rect(body, b + 6),
            "Glass clock: glass-style digits (off: solid white)",
            d.clock_glass_digits,
            "desk",
            "clock_glass_digits",
        );
        slider_row(
            ui,
            row_rect(body, b + 7),
            "Glass clock: glass opacity (it stays liquid glass)",
            d.clock_opacity,
            (0.0, 1.0),
            format!("{:.0}%", d.clock_opacity * 100.0),
            "desk",
            "clock_opacity",
        );
        let row = row_rect(body, b + 8);
        slider_row(
            ui,
            row,
            "Glass clock: tint colour",
            d.clock_tint_hue,
            (0.0, 360.0),
            format!("{:.0}\u{b0}", d.clock_tint_hue),
            "desk",
            "clock_tint_hue",
        );
        ui.p.fill_circle(row.right() - 54.0 - 176.0 - 16.0, row.cy(), 7.0, hue_dot(d.clock_tint_hue));
        slider_row(
            ui,
            row_rect(body, b + 9),
            "Glass clock: tint strength (0 = clear glass)",
            d.clock_tint,
            (0.0, 1.0),
            format!("{:.0}%", d.clock_tint * 100.0),
            "desk",
            "clock_tint",
        );
        slider_row(
            ui,
            row_rect(body, b + 10),
            "Glass clock: saturation (colour boost)",
            d.clock_sat,
            (0.0, 3.0),
            format!("{:.0}%", d.clock_sat * 100.0),
            "desk",
            "clock_sat",
        );
    }

    fn notch(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        let chosen = self.cfg.notch.widgets.clone();
        ui.p.text(
            &format!(
                "Pick up to {MAX_NOTCH} widgets for the closed notch. Use the arrows below to change their order."
            ),
            Rect::new(body.x + 10.0, body.y, body.w - 20.0, 18.0),
            &TextStyle::new(12.0, palette::TEXT_DIM),
        );
        let cols = 4;
        let gap = 8.0;
        let cw = (body.w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = 36.0;
        let top = body.y + 26.0;
        for (i, (id, name)) in NOTCH_CHOICES.iter().enumerate() {
            let (cx, cy) = (i % cols, i / cols);
            let cr = Rect::new(body.x + cx as f32 * (cw + gap), top + cy as f32 * (ch + gap), cw, ch);
            let pos = chosen.iter().position(|w| w == *id);
            if chip(ui, cr, name, pos.is_some(), pos.map(|p| p + 1), accent) {
                let mut next = chosen.clone();
                match pos {
                    Some(p) => {
                        next.remove(p);
                    }
                    None if next.len() < MAX_NOTCH => next.push(id.to_string()),
                    None => {
                        self.say(&format!("Only {MAX_NOTCH} fit. Remove one first."), false);
                        continue;
                    }
                }
                put(ui, "notch", "widgets", list_value(&next));
            }
        }
        // reorder what is chosen
        let oy = top + NOTCH_CHOICES.len().div_ceil(cols) as f32 * (ch + gap) + 6.0;
        if chosen.len() > 1 {
            ui.p.text("Order", Rect::new(body.x + 10.0, oy, 200.0, 16.0), &TextStyle::new(11.5, FAINT).semibold());
            if let Some(next) = order_row(ui, Rect::new(body.x, oy + 20.0, body.w, 32.0), &chosen, &NOTCH_CHOICES, 4) {
                put(ui, "notch", "widgets", list_value(&next));
            }
        }
        ui.p.text(
            "They show while nothing is playing. With the pill style they appear when you hover it.",
            Rect::new(body.x + 10.0, oy + 58.0, body.w - 20.0, 18.0),
            &TextStyle::new(11.5, FAINT).wrap(),
        );
    }

    /// Settings → Glass: one slider for each dial of the Alcove glass edge.
    fn dock(&mut self, ui: &mut Ui, body: Rect, page: u8) {
        let d = self.cfg.dock.clone();
        toggle_row(ui, dock_row(body, 0, page), "Show the dock", d.enabled, "dock", "enabled");
        toggle_row(ui, dock_row(body, 1, page), "Auto-hide", d.auto_hide, "dock", "auto_hide");
        toggle_row(ui, dock_row(body, 2, page), "Hide the Windows taskbar", d.hide_taskbar, "dock", "hide_taskbar");
        toggle_row(ui, dock_row(body, 3, page), "Show open apps", d.show_running, "dock", "show_running");
        slider_row(
            ui,
            dock_row(body, 4, page),
            "Icon size",
            d.icon_size,
            (32.0, 96.0),
            format!("{:.0}", d.icon_size),
            "dock",
            "icon_size",
        );
        slider_row(
            ui,
            dock_row(body, 5, page),
            "Magnification",
            d.magnify,
            (1.0, 2.2),
            format!("{:.1}x", d.magnify),
            "dock",
            "magnify",
        );
        slider_row(
            ui,
            dock_row(body, 6, page),
            "Dock darkness (higher = darker, more solid)",
            d.opacity,
            (0.1, 1.0),
            format!("{:.0}%", d.opacity * 100.0),
            "dock",
            "opacity",
        );
        slider_row(
            ui,
            dock_row(body, 7, page),
            "Distance from the bottom",
            d.bottom_margin,
            (0.0, 40.0),
            format!("{:.0}", d.bottom_margin),
            "dock",
            "bottom_margin",
        );
        slider_row(
            ui,
            dock_row(body, 8, page),
            "Rim thickness",
            d.rim_width,
            (0.0, 4.0),
            format!("{:.1}", d.rim_width),
            "dock",
            "rim_width",
        );
        slider_row(
            ui,
            dock_row(body, 9, page),
            "Rim brightness",
            d.rim_bright,
            (0.0, 1.0),
            format!("{:.0}%", d.rim_bright * 100.0),
            "dock",
            "rim_bright",
        );
        toggle_row(ui, dock_row(body, 10, page), "Melt into the screen edge", d.melt, "dock", "melt");
        let l = self.cfg.launcher.clone();
        slider_row(
            ui,
            dock_row(body, 11, page),
            "Launcher blur",
            l.blur,
            (0.0, 1.0),
            format!("{:.0}%", l.blur * 100.0),
            "launcher",
            "blur",
        );
        slider_row(
            ui,
            dock_row(body, 12, page),
            "Launcher darkness",
            l.dark,
            (0.2, 0.95),
            format!("{:.0}%", l.dark * 100.0),
            "launcher",
            "dark",
        );
        toggle_row(ui, dock_row(body, 13, page), "Launcher animations", l.animate, "launcher", "animate");
        toggle_row(ui, dock_row(body, 14, page), "Launcher light look (off = dark)", l.light, "launcher", "light");
        slider_row(
            ui,
            dock_row(body, 15, page),
            "Launcher size",
            l.size,
            (0.5, 1.5),
            format!("{:.0}%", l.size * 100.0),
            "launcher",
            "size",
        );
        label(ui, dock_row(body, 16, page), "Dock: live blur (always on)");
        label(ui, dock_row(body, 17, page), "Launcher: live blur (always on)");
        label(ui, dock_row(body, 18, page), "Menu bar: live blur (always on)");
        toggle_row(
            ui,
            dock_row(body, 20, page),
            "Launcher: one box (off = two boxes)",
            l.single_box,
            "launcher",
            "single_box",
        );
        toggle_row(
            ui,
            dock_row(body, 21, page),
            "Launcher: the single box is a square",
            l.square_box,
            "launcher",
            "square_box",
        );
        slider_row(
            ui,
            dock_row(body, 22, page),
            "Dock blur (0 = clear glass)",
            d.blur,
            (0.0, 1.0),
            format!("{:.0}%", d.blur * 100.0),
            "dock",
            "blur",
        );
        toggle_row(
            ui,
            dock_row(body, 23, page),
            "Dock: bending glass edge (hides it from screenshots)",
            d.refract,
            "dock",
            "refract",
        );
        slider_row(
            ui,
            dock_row(body, 19, page),
            "Launcher tint (dark look)",
            l.tint,
            (0.0, 0.6),
            format!("{:.0}%", l.tint * 100.0),
            "launcher",
            "tint",
        );
        slider_row(
            ui,
            dock_row(body, 24, page),
            "Mac 27: search bar blur (0 = clear)",
            l.blur_bar,
            (0.0, 1.0),
            format!("{:.0}%", l.blur_bar * 100.0),
            "launcher",
            "blur_bar",
        );
        slider_row(
            ui,
            dock_row(body, 25, page),
            "Mac 27: Siri card blur (0 = clear)",
            l.blur_card,
            (0.0, 1.0),
            format!("{:.0}%", l.blur_card * 100.0),
            "launcher",
            "blur_card",
        );
        slider_row(
            ui,
            dock_row(body, 26, page),
            "Mac 27: results panel blur (0 = clear)",
            l.blur_panel,
            (0.0, 1.0),
            format!("{:.0}%", l.blur_panel * 100.0),
            "launcher",
            "blur_panel",
        );
        // p614
        slider_row(
            ui,
            dock_row(body, 77, page),
            "Results panel: black tint (0% as it is, 100% almost black)",
            l.results_black,
            (0.0, 1.0),
            format!("{:.0}%", l.results_black * 100.0),
            "launcher",
            "results_black",
        );
        toggle_row(
            ui,
            dock_row(body, 27, page),
            "Mac 27: glassy blur (off = classic)",
            l.glass_fx,
            "launcher",
            "glass_fx",
        );
        toggle_row(
            ui,
            dock_row(body, 28, page),
            "Mac 27: Ask Siri in right-click menu",
            l.ask_siri_menu,
            "launcher",
            "ask_siri_menu",
        );
        slider_row(
            ui,
            dock_row(body, 29, page),
            "Glass edge bend: launcher, menus (0 = off)",
            l.glass_lens,
            (0.0, 1.0),
            format!("{:.0}%", l.glass_lens * 100.0),
            "launcher",
            "glass_lens",
        );
        toggle_row(
            ui,
            dock_row(body, 34, page),
            "Glass edge bend on the dock too",
            l.glass_dock,
            "launcher",
            "glass_dock",
        );
        toggle_row(
            ui,
            dock_row(body, 35, page),
            "Glass edge: Apple's way (off = only refract what is under the glass, stretched to its edges)",
            l.glass_out,
            "launcher",
            "glass_out",
        );
        slider_row(
            ui,
            dock_row(body, 36, page),
            "Launcher blur strength (0 = default; the glass blur slider scales it too)",
            l.own_blur,
            (0.0, 1.0),
            if l.own_blur <= 0.0 { "Default".to_string() } else { format!("{:.0}%", l.own_blur * 100.0) },
            "launcher",
            "own_blur",
        );
        toggle_row(
            ui,
            dock_row(body, 41, page),
            "Results blur fades all the way to light (off: fades gently)",
            l.blur_fade_strong,
            "launcher",
            "blur_fade_strong",
        );
        slider_row(
            ui,
            dock_row(body, 39, page),
            "Glass rim width (how much of the edge bends)",
            l.glass_band,
            (8.0, 160.0),
            format!("{:.0} px", l.glass_band),
            "launcher",
            "glass_band",
        );
        slider_row(
            ui,
            dock_row(body, 40, page),
            "Glass bend depth",
            l.glass_pull,
            (0.3, 4.0),
            format!("{:.0}%", l.glass_pull * 100.0),
            "launcher",
            "glass_pull",
        );
        slider_row(
            ui,
            dock_row(body, 37, page),
            "Siri orb size",
            l.orb_size,
            (0.7, 2.2),
            format!("{:.0}%", l.orb_size * 100.0),
            "launcher",
            "orb_size",
        );
        slider_row(
            ui,
            dock_row(body, 38, page),
            "Siri orb up / down",
            l.orb_y,
            (-60.0, 300.0),
            format!("{:+.0}", l.orb_y),
            "launcher",
            "orb_y",
        );
        slider_row(
            ui,
            dock_row(body, 30, page),
            "Mac 27: search bar width (100% = Apple's)",
            l.bar_wide,
            (0.75, 1.6),
            format!("{:.0}%", l.bar_wide * 100.0),
            "launcher",
            "bar_wide",
        );
        // p627: Siri's own two, not the launcher's
        slider_row(
            ui,
            dock_row(body, 78, page),
            "Siri panel: width (its own; 100% = Apple's shape)",
            l.siri_width,
            (0.85, 1.6),
            format!("{:.0}%", l.siri_width * 100.0),
            "launcher",
            "siri_width",
        );
        slider_row(
            ui,
            dock_row(body, 79, page),
            "Siri panel: blur (its own; times the blur of all glass)",
            l.siri_blur(),
            (0.0, 2.0),
            format!("{:.0}%", l.siri_blur() * 100.0),
            "launcher",
            "lg_blur_siri",
        );
        slider_row(
            ui,
            dock_row(body, 31, page),
            "Mac 27: edge light thickness",
            l.lit_width,
            (0.4, 2.5),
            format!("{:.2}", l.lit_width),
            "launcher",
            "lit_width",
        );
        slider_row(
            ui,
            dock_row(body, 32, page),
            "Mac 27: edge light brightness",
            l.lit_bright,
            (0.0, 2.0),
            format!("{:.0}%", l.lit_bright * 100.0),
            "launcher",
            "lit_bright",
        );
        slider_row(
            ui,
            dock_row(body, 33, page),
            "Mac 27: edge light length",
            l.lit_fade,
            (0.08, 0.45),
            format!("{:.0}%", l.lit_fade * 100.0),
            "launcher",
            "lit_fade",
        );
        toggle_row(
            ui,
            dock_row(body, 42, page),
            "Clear icons (glass): dock and launcher",
            d.clear_icons,
            "dock",
            "clear_icons",
        );
        let l2 = &self.cfg.launcher;
        slider_row(
            ui,
            dock_row(body, 45, page),
            "Launcher bottom stretch (0 = like the other edges)",
            l2.glass_stretch,
            (0.0, 1.0),
            format!("{:.0}%", l2.glass_stretch * 100.0),
            "launcher",
            "glass_stretch",
        );
        slider_row(
            ui,
            dock_row(body, 46, page),
            "Glass colour fringe (rainbow at the edges)",
            l2.glass_fringe,
            (0.0, 1.0),
            format!("{:.0}%", l2.glass_fringe * 100.0),
            "launcher",
            "glass_fringe",
        );
        slider_row(
            ui,
            dock_row(body, 47, page),
            "Live glass: blur amount",
            l2.glass_blur_k,
            (0.0, 3.0),
            format!("{:.0}%", l2.glass_blur_k * 100.0),
            "launcher",
            "glass_blur_k",
        );
        slider_row(
            ui,
            dock_row(body, 48, page),
            "Live glass: tint colour",
            l2.glass_tint_hue,
            (0.0, 360.0),
            format!("{:.0}°", l2.glass_tint_hue),
            "launcher",
            "glass_tint_hue",
        );
        slider_row(
            ui,
            dock_row(body, 49, page),
            "Live glass: tint strength (0 = clear glass)",
            l2.glass_tint,
            (0.0, 1.0),
            format!("{:.0}%", l2.glass_tint * 100.0),
            "launcher",
            "glass_tint",
        );
        slider_row(
            ui,
            dock_row(body, 50, page),
            "Live glass: jelly (how much it swells when pressed)",
            l2.glass_jelly,
            (0.0, 2.0),
            format!("{:.0}%", l2.glass_jelly * 100.0),
            "launcher",
            "glass_jelly",
        );
        slider_row(
            ui,
            dock_row(body, 52, page),
            "Live glass: shadow (lighter over light backgrounds)",
            l2.glass_shadow,
            (0.0, 1.0),
            format!("{:.0}%", l2.glass_shadow * 100.0),
            "launcher",
            "glass_shadow",
        );
        let mat = l2.glass_materialize;
        toggle_row(
            ui,
            dock_row(body, 53, page),
            "Live glass: materialize (the refraction grows in as glass appears)",
            mat,
            "launcher",
            "glass_materialize",
        );
        toggle_row(
            ui,
            dock_row(body, 54, page),
            "Top bar: macOS volume & brightness pop-ups (off: the notch shows them)",
            self.cfg.menubar.mac_hud,
            "menubar",
            "mac_hud",
        );
        toggle_row(
            ui,
            dock_row(body, 44, page),
            "Launcher glass: light (half the blur, refraction and rich colour; the glass blur slider scales it)",
            self.cfg.launcher.glass_light,
            "launcher",
            "glass_light",
        );
        toggle_row(
            ui,
            dock_row(body, 43, page),
            "Control Center: white rims on the buttons (off: the corners bend more)",
            self.cfg.menubar.cc_rims,
            "menubar",
            "cc_rims",
        );
        toggle_row(
            ui,
            dock_row(body, 55, page),
            "Dock: glass icons (every icon as thick glass, its edge bending with a colour fringe)",
            self.cfg.dock.glass_icons,
            "dock",
            "glass_icons",
        );
        toggle_row(
            ui,
            dock_row(body, 56, page),
            "Dock: tinted glass icons (grey glass, the symbol in light grey)",
            self.cfg.dock.tinted_icons,
            "dock",
            "tinted_icons",
        );
        toggle_row(
            ui,
            dock_row(body, 57, page),
            "Glass: clear look (Control Center, volume pop-up, Sound mixer: clear glass, hairline edge)",
            self.cfg.menubar.clear_glass,
            "menubar",
            "clear_glass",
        );
        toggle_row(
            ui,
            dock_row(body, 67, page),
            "Glass: Apple's grey tint (always there: Control Center, the menu bar's panels, the dock)",
            self.cfg.menubar.grey_tint,
            "menubar",
            "grey_tint",
        );
        toggle_row(
            ui,
            dock_row(body, 69, page),
            "Glass: rim glow (a very faint glow from every glass rim into the glass, where its light is, as Apple's)",
            self.cfg.menubar.rim_glow,
            "menubar",
            "rim_glow",
        );
        slider_row(
            ui,
            dock_row(body, 70, page),
            "Glass: rim glow strength (100% = as faint as Apple's Control Center icons)",
            self.cfg.menubar.rim_glow_k,
            (0.0, 3.0),
            format!("{:.0}%", self.cfg.menubar.rim_glow_k * 100.0),
            "menubar",
            "rim_glow_k",
        );
        slider_row(
            ui,
            dock_row(body, 68, page),
            "Glass: blur behind everything (menu bar, menus, Control Center, widgets, dock, launcher, Siri; 0 = none)",
            self.cfg.launcher.glass_blur_k,
            (0.0, 3.0),
            format!("{:.0}%", self.cfg.launcher.glass_blur_k * 100.0),
            "launcher",
            "glass_blur_k",
        );
        slider_row(
            ui,
            dock_row(body, 72, page),
            "Blur: dock (times the blur above)",
            self.cfg.launcher.lg_blur_dock,
            (0.0, 2.0),
            format!("{:.0}%", self.cfg.launcher.lg_blur_dock * 100.0),
            "launcher",
            "lg_blur_dock",
        );
        slider_row(
            ui,
            dock_row(body, 73, page),
            "Blur: menu bar, Control Center and widgets (times the blur above)",
            self.cfg.launcher.lg_blur_bar,
            (0.0, 2.0),
            format!("{:.0}%", self.cfg.launcher.lg_blur_bar * 100.0),
            "launcher",
            "lg_blur_bar",
        );
        slider_row(
            ui,
            dock_row(body, 74, page),
            "Blur: desktop widgets (times the blur above)",
            self.cfg.launcher.lg_blur_desk,
            (0.0, 2.0),
            format!("{:.0}%", self.cfg.launcher.lg_blur_desk * 100.0),
            "launcher",
            "lg_blur_desk",
        );
        slider_row(
            ui,
            dock_row(body, 75, page),
            "Blur: launcher (times the blur above; Siri has its own, on the Launcher page)",
            self.cfg.launcher.lg_blur_launcher,
            (0.0, 2.0),
            format!("{:.0}%", self.cfg.launcher.lg_blur_launcher * 100.0),
            "launcher",
            "lg_blur_launcher",
        );
        // p607
        slider_row(
            ui,
            dock_row(body, 76, page),
            "Blur: launcher results panel (its own: the same number blurs as much as the launcher)",
            self.cfg.launcher.lg_blur_results,
            (0.0, 2.0),
            format!("{:.0}%", self.cfg.launcher.lg_blur_results * 100.0),
            "launcher",
            "lg_blur_results",
        );
        toggle_row(
            ui,
            dock_row(body, 58, page),
            "Glass: thick look (bigger glass bends deeper, bright rims, a soft shadow; off: the thin look)",
            self.cfg.menubar.thick_glass,
            "menubar",
            "thick_glass",
        );
        toggle_row(
            ui,
            dock_row(body, 59, page),
            "Glass: lighter mode (less work for the graphics card: ~60 fps behind glass, no colour fringe, softer frost)",
            self.cfg.menubar.glass_lite,
            "menubar",
            "glass_lite",
        );
        toggle_row(
            ui,
            dock_row(body, 60, page),
            "Liquid glass (off: plain blur everywhere except the desktop widgets)",
            self.cfg.menubar.liquid_glass,
            "menubar",
            "liquid_glass",
        );
        toggle_row(
            ui,
            dock_row(body, 61, page),
            "Glass: macOS 26 look (a lighter body; off: the look before)",
            self.cfg.menubar.tahoe_glass,
            "menubar",
            "tahoe_glass",
        );
        toggle_row(
            ui,
            dock_row(body, 62, page),
            "Full power: the old, heavier glass and animations (more CPU, GPU and battery; off: power saver)",
            self.cfg.appearance.full_power,
            "appearance",
            "full_power",
        );
        toggle_row(
            ui,
            dock_row(body, 63, page),
            "Glass: one-pass shader (much lighter on the graphics card, same look; off: the old way)",
            self.cfg.menubar.glass_shader,
            "menubar",
            "glass_shader",
        );
        // p556
        toggle_row(
            ui,
            dock_row(body, 71, page),
            "Glass: show in screenshots and recordings (experimental: films each window behind the glass)",
            self.cfg.menubar.see_through,
            "menubar",
            "see_through",
        );
        toggle_row(
            ui,
            dock_row(body, 64, page),
            "macOS 26 Control Center: edit mode with the gallery, thin sliders, its colours (off: the look before)",
            self.cfg.menubar.cc26,
            "menubar",
            "cc26",
        );
        toggle_row(
            ui,
            dock_row(body, 65, page),
            "Switcher (Alt+Tab): macOS 26 look with app icons on liquid glass (off: the launcher's switcher)",
            self.cfg.launcher.switch26,
            "launcher",
            "switch26",
        );
        toggle_row(
            ui,
            dock_row(body, 66, page),
            "Custom Alt+Tab switcher (off: Windows' own Alt+Tab)",
            self.cfg.hotkeys.custom_switch,
            "hotkeys",
            "custom_switch",
        );
    }
    fn glass(&mut self, ui: &mut Ui, body: Rect) {
        let g = self.cfg.glass.clone();
        // (label, value, range, shown, key)
        let rows: [(&str, f32, (f32, f32), String, &str); 22] = [
            ("Edge width", g.edge_width, (20.0, 160.0), format!("{:.0}", g.edge_width), "edge_width"),
            ("Warp strength", g.pull, (0.0, 60.0), format!("{:.0}", g.pull), "pull"),
            ("Bend curve", g.bend, (0.8, 3.0), format!("{:.1}", g.bend), "bend"),
            ("Edge opacity", g.strength, (0.3, 1.0), format!("{:.0}%", g.strength * 100.0), "strength"),
            ("Corner warp", g.corner, (0.0, 1.0), format!("{:.0}%", g.corner * 100.0), "corner"),
            ("Colour fringing", g.fringe, (0.0, 0.2), format!("{:.0}%", g.fringe * 500.0), "fringe"),
            ("Outer edge softness", g.softness, (0.5, 12.0), format!("{:.1}", g.softness), "softness"),
            ("Middle glass", g.middle, (0.0, 1.0), format!("{:.0}%", g.middle * 100.0), "middle"),
            ("Middle warp", g.middle_warp, (0.0, 1.0), format!("{:.0}%", g.middle_warp * 100.0), "middle_warp"),
            ("Middle blur", g.middle_blur, (0.0, 6.0), format!("{:.1}", g.middle_blur), "middle_blur"),
            ("Bottom fade amount", g.fade_amount, (0.0, 1.0), format!("{:.0}%", g.fade_amount * 100.0), "fade_amount"),
            ("Bottom fade start", g.fade_start, (0.5, 3.0), format!("{:.1}", g.fade_start), "fade_start"),
            ("Glow fade-in speed", g.glow_in, (2.0, 30.0), format!("{:.0}", g.glow_in), "glow_in"),
            ("Live refresh (ms)", g.live_ms, (80.0, 500.0), format!("{:.0}", g.live_ms), "live_ms"),
            ("Live melt time (s)", g.melt, (0.03, 0.5), format!("{:.2}", g.melt), "melt"),
            ("Sharpen when left", g.sharpen_at, (0.02, 0.5), format!("{:.0}%", g.sharpen_at * 100.0), "sharpen_at"),
            (
                "Full-detail zone",
                g.sharp_zone,
                (0.3, 4.0),
                if g.sharp_zone >= 3.95 { "Everywhere".to_string() } else { format!("{:.1}x", g.sharp_zone) },
                "sharp_zone",
            ),
            ("Edge highlight", g.edge_light, (0.0, 1.0), format!("{:.0}%", g.edge_light * 100.0), "edge_light"),
            ("Frost tint", g.tint, (0.0, 1.0), format!("{:.0}%", g.tint * 100.0), "tint"),
            ("Readability dim", g.readable, (0.0, 1.0), format!("{:.0}%", g.readable * 100.0), "readable"),
            ("Stretch lean", g.fan, (0.0, 1.2), format!("{:.2}", g.fan), "fan"),
            ("Stretch length", g.stretch_len, (0.5, 1.6), format!("{:.2}x", g.stretch_len), "stretch_len"),
        ];
        for (i, (text, val, range, shown, key)) in rows.into_iter().enumerate() {
            slider_row(ui, row_rect(body, i), text, val, range, shown, "glass", key);
        }
        let d = crate::config::GlassCfg::default();
        toggle_row(ui, row_rect(body, 22), "Stretch edge (iOS look)", g.stretch, "glass", "stretch");
        label(ui, row_rect(body, 24), "Real glass bend (Snell's law): always on, everywhere");
        toggle_row(ui, row_rect(body, 31), "Press glow (Alcove)", g.glow, "glass", "glow");
        let amt = ("Press glow strength", g.glow_amount, (0.0, 1.0), format!("{:.0}%", g.glow_amount * 100.0));
        slider_row(ui, row_rect(body, 32), amt.0, amt.1, amt.2, amt.3, "glass", "glow_amount");
        let snell_rows: [(&str, f32, (f32, f32), String, &str); 3] = [
            ("Snell: glass index", g.snell_ior, (1.05, 2.4), format!("{:.2}", g.snell_ior), "snell_ior"),
            ("Snell: edge thickness", g.snell_thick, (0.3, 4.0), format!("{:.1}", g.snell_thick), "snell_thick"),
            ("Snell: edge roundness", g.snell_round, (2.0, 6.0), format!("{:.1}", g.snell_round), "snell_round"),
        ];
        for (i, (text, val, range, shown, key)) in snell_rows.into_iter().enumerate() {
            slider_row(ui, row_rect(body, 25 + i), text, val, range, shown, "glass", key);
        }
        let light_rows: [(&str, f32, (f32, f32), String, &str); 3] = [
            ("Rim light direction", g.light_angle, (0.0, 360.0), format!("{:.0}°", g.light_angle), "light_angle"),
            ("Follows the light", g.light_dir, (0.0, 1.0), format!("{:.0}%", g.light_dir * 100.0), "light_dir"),
            ("Rim light width", g.light_width, (0.8, 6.0), format!("{:.1}", g.light_width), "light_width"),
        ];
        for (i, (text, val, range, shown, key)) in light_rows.into_iter().enumerate() {
            slider_row(ui, row_rect(body, 28 + i), text, val, range, shown, "glass", key);
        }
        let b = row_rect(body, 23);
        let style = ButtonStyle::filled(Color::white(0.07)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(b.x, b.y, 190.0, b.h), "Reset to defaults", None, style) {
            let mut before: Before = Vec::new();
            for (key, v, now) in [
                ("edge_width", d.edge_width, g.edge_width),
                ("pull", d.pull, g.pull),
                ("bend", d.bend, g.bend),
                ("strength", d.strength, g.strength),
                ("corner", d.corner, g.corner),
                ("fringe", d.fringe, g.fringe),
                ("softness", d.softness, g.softness),
                ("middle", d.middle, g.middle),
                ("middle_warp", d.middle_warp, g.middle_warp),
                ("middle_blur", d.middle_blur, g.middle_blur),
                ("fade_amount", d.fade_amount, g.fade_amount),
                ("fade_start", d.fade_start, g.fade_start),
                ("glow_in", d.glow_in, g.glow_in),
                ("live_ms", d.live_ms, g.live_ms),
                ("melt", d.melt, g.melt),
                ("sharpen_at", d.sharpen_at, g.sharpen_at),
                ("sharp_zone", d.sharp_zone, g.sharp_zone),
                ("edge_light", d.edge_light, g.edge_light),
                ("tint", d.tint, g.tint),
                ("readable", d.readable, g.readable),
                ("fan", d.fan, g.fan),
                ("stretch_len", d.stretch_len, g.stretch_len),
                ("snell_ior", d.snell_ior, g.snell_ior),
                ("snell_thick", d.snell_thick, g.snell_thick),
                ("snell_round", d.snell_round, g.snell_round),
                ("light_angle", d.light_angle, g.light_angle),
                ("light_dir", d.light_dir, g.light_dir),
                ("light_width", d.light_width, g.light_width),
                ("glow_amount", d.glow_amount, g.glow_amount),
            ] {
                put(ui, "glass", key, format!("{v:.2}"));
                before.push(("glass".into(), key.into(), format!("{now:.2}")));
            }
            self.say_undo("Glass reset to its defaults", before);
        }
    }

    fn tabs(&mut self, ui: &mut Ui, body: Rect) {
        let order = tab_order(&self.cfg.tabs.order);
        ui.p.text(
            "Use the arrows to change the order of the tabs in the header. Home always stays first.",
            Rect::new(body.x + 10.0, body.y, body.w - 20.0, 18.0),
            &TextStyle::new(12.0, palette::TEXT_DIM),
        );
        let top = body.y + 28.0;
        if let Some(next) = order_row(ui, Rect::new(body.x, top, body.w, 32.0), &order, &TAB_CHOICES, 4) {
            put(ui, "tabs", "order", list_value(&next));
        }
        let rows = order.len().div_ceil(4) as f32;
        let by = top + rows * 40.0 + 6.0;
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(body.x, by, 170.0, 30.0), "Reset order", Some(Icon::Refresh), style) {
            let old = list_value(&self.cfg.tabs.order);
            put(ui, "tabs", "order", "[]".to_string());
            self.say_undo("Tab order reset", vec![("tabs".into(), "order".into(), old)]);
        }
        ui.p.text(
            "Tabs for modules you switched off are hidden.",
            Rect::new(body.x + 182.0, by, body.w - 182.0, 30.0),
            &TextStyle::new(11.5, FAINT).wrap(),
        );
    }

    /// The keys were recorded (or the recording was cancelled with Esc).
    fn apply_keys(&mut self, mods: u32, vk: u32) {
        self.recording = false;
        if vk == 0x1B && mods == 0 {
            self.say("Recording cancelled", false);
            return;
        }
        match crate::lowkeys::describe(mods, vk) {
            Some(name) => match crate::hotkeys::check_combo(&name) {
                Ok(()) => {
                    self.combo_keys = name;
                    self.say("Keys recorded", true);
                }
                Err(e) => self.say(e, false),
            },
            None => self.say("That key can't be used here, try another one", false),
        }
    }

    /// Check what was entered and add the combo; returns the new list to save.
    fn add_combo(&mut self) -> Option<Vec<String>> {
        let keys = self.combo_keys.trim().to_string();
        if keys.is_empty() {
            self.say("Click the keys button and press the keys first", false);
            return None;
        }
        if let Err(e) = crate::hotkeys::check_combo(&keys) {
            self.say(e, false);
            return None;
        }
        let target = self.combo_target.text().trim().replace('|', " ");
        if target.is_empty() {
            self.say("Choose what it should open: the Apps menu, or type a folder or link", false);
            return None;
        }
        let mut items = self.cfg.combos.items.clone();
        // the same keys again replace the old combo
        items.retain(|s| !crate::hotkeys::split_item(s).0.eq_ignore_ascii_case(&keys));
        if items.len() >= 12 {
            self.say("That is the most combos (12)", false);
            return None;
        }
        let label = if target == self.combo_path { self.combo_label.replace('|', " ") } else { String::new() };
        items.push(if label.is_empty() { format!("{keys}|{target}") } else { format!("{keys}|{target}|{label}") });
        self.combo_keys.clear();
        self.combo_target.clear();
        self.combo_label.clear();
        self.combo_path.clear();
        self.say("Combo added", true);
        Some(items)
    }

    /// Find the installed apps in the background (the first time the menu is opened).
    fn load_apps(&mut self) {
        if self.apps_started {
            return;
        }
        self.apps_started = true;
        let slot = self.apps.clone();
        let _ = std::thread::Builder::new().name("combo-apps".into()).spawn(move || {
            let mut v = crate::dock::installed_apps();
            v.sort_by_key(|(n, _)| n.to_lowercase());
            v.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
            if let Ok(mut g) = slot.lock() {
                *g = Some(v);
            }
        });
    }

    fn combos(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        // keys that were just recorded
        if let Some((m, vk)) = crate::lowkeys::take_captured() {
            self.apply_keys(m, vk);
        }
        let rec = crate::lowkeys::capturing();
        if self.recording && !rec {
            // ran out of time
            self.recording = false;
            crate::lowkeys::cancel_capture();
        }
        if self.apps_started && !self.apps_loaded {
            match self.apps.lock().ok().and_then(|mut g| g.take()) {
                Some(v) => {
                    self.app_list = v;
                    self.apps_loaded = true;
                }
                None => ui.animate(),
            }
        }
        if rec {
            // keep drawing, so the end of the recording is noticed
            ui.animate();
        }

        let row = row_rect(body, 0);
        ui.p.text(
            "Your own hotkeys. Click the keys button, press the keys, then choose what to open.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, palette::TEXT_DIM).wrap(),
        );
        let row = row_rect(body, 1);
        let add = Rect::new(row.right() - 64.0, row.y + 2.0, 64.0, row.h - 4.0);
        let apps = Rect::new(add.x - 8.0 - 84.0, row.y + 2.0, 84.0, row.h - 4.0);
        let kb = Rect::new(row.x, row.y + 2.0, 176.0, row.h - 4.0);
        let tf = Rect::new(kb.right() + 8.0, row.y + 2.0, (apps.x - 8.0) - (kb.right() + 8.0), row.h - 4.0);
        let (text, style) = if rec {
            ("Press the keys…".to_string(), ButtonStyle::inverted())
        } else if self.combo_keys.is_empty() {
            ("Click, then press keys".to_string(), ButtonStyle::filled(Color::white(0.10)))
        } else {
            (self.combo_keys.clone(), ButtonStyle::filled(Color::white(0.10)))
        };
        if push(ui, kb, &text, Some(Icon::Keyboard), style) {
            if rec {
                self.recording = false;
                crate::lowkeys::cancel_capture();
            } else {
                self.recording = true;
                self.focus = Focus::None;
                ui.fx.keyboard_focus = Some(false);
                crate::lowkeys::start_capture(self.hwnd.hwnd());
            }
        }
        if field_box(ui, &mut self.combo_target, tf, "Apps menu, or a folder or link", self.focus == Focus::ComboTarget)
        {
            self.focus = Focus::ComboTarget;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, apps, "Apps", Some(Icon::Grid), ButtonStyle::filled(Color::white(0.10))) {
            self.picker = !self.picker;
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
            if self.picker {
                self.load_apps();
            }
        }
        if push(ui, add, "Add", None, ButtonStyle::inverted()) {
            if let Some(list) = self.add_combo() {
                put(ui, "combos", "items", list_value(&list));
            }
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        if self.picker {
            self.picker_menu(ui, body, accent);
            return;
        }
        let items = self.cfg.combos.items.clone();
        if items.is_empty() {
            let row = row_rect(body, 2);
            ui.p.text(
                "No combos yet. Example: Win+B opens your default browser.",
                Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
                &TextStyle::new(11.5, FAINT).wrap(),
            );
        }
        for (i, item) in items.iter().enumerate().take(12) {
            let row = row_rect(body, 2 + i);
            let (keys, target, label) = crate::hotkeys::split_item(item);
            label_row(ui, row, keys);
            let x = row.x + 170.0;
            let shown = if label.is_empty() { target } else { label };
            ui.p.text(
                &crate::util::one_line(shown),
                Rect::new(x, row.y, row.right() - x - 48.0, row.h),
                &TextStyle::new(12.0, palette::TEXT_DIM),
            );
            let rm = Rect::new(row.right() - 38.0, row.y + 4.0, 28.0, row.h - 8.0);
            if ui.icon_button(rm, Icon::Close, ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM)) {
                let mut next = items.clone();
                next.remove(i);
                put(ui, "combos", "items", list_value(&next));
                let old = vec![("combos".into(), "items".into(), list_value(&items))];
                self.say_undo("Shortcut removed", old);
            }
        }
    }

    /// The menu of all apps (and the default browser): search, scroll, click one.
    fn picker_menu(&mut self, ui: &mut Ui, body: Rect, _accent: Color) {
        let row = row_rect(body, 2);
        let close = Rect::new(row.right() - 84.0, row.y + 2.0, 84.0, row.h - 4.0);
        let find = Rect::new(row.x, row.y + 2.0, close.x - 8.0 - row.x, row.h - 4.0);
        if field_box(ui, &mut self.combo_find, find, "Search your apps", self.focus == Focus::ComboFind) {
            self.focus = Focus::ComboFind;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, close, "Close", Some(Icon::Close), ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM)) {
            self.picker = false;
            self.radial_slot = None;
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
            return;
        }
        let q = self.combo_find.text().trim().to_lowercase();
        let mut entries: Vec<(&str, &str)> = Vec::new();
        if q.is_empty() || "default browser".contains(&q) {
            entries.push(("Default browser", "browser"));
        }
        entries.extend(
            self.app_list
                .iter()
                .filter(|(n, _)| q.is_empty() || n.to_lowercase().contains(&q))
                .map(|(n, p)| (n.as_str(), p.as_str())),
        );
        let pitch = ROW_H + ROW_GAP;
        let area = Rect::new(body.x, row_rect(body, 3).y, body.w, 8.0 * pitch - ROW_GAP);
        let content_h = entries.len() as f32 * pitch;
        let off = crate::alcove::scroll_rows(ui, area, &mut self.pick_scroll, content_h, pitch, "combo-pick");
        let was_live = ui.interactive;
        // rows scrolled out of view must not answer the pointer
        ui.interactive = was_live && ui.input.mouse.is_some_and(|(x, y)| area.contains(x, y));
        ui.p.push_scroll_clip(area, off, content_h - area.h - off);
        let mut chosen: Option<(String, String)> = None;
        for (i, (name, path)) in entries.iter().enumerate() {
            let r = Rect::new(area.x, area.y - off + i as f32 * pitch, area.w, ROW_H);
            if r.bottom() < area.y || r.y > area.bottom() {
                continue;
            }
            let hover = ui.hovered(r);
            ui.row_bg(r, hover, None);
            ui.p.text(name, Rect::new(r.x + 12.0, r.y, r.w - 24.0, r.h), &TextStyle::new(13.0, TEXT));
            if ui.clicked(r) {
                chosen = Some((name.to_string(), path.to_string()));
            }
        }
        if !self.apps_loaded {
            let r = Rect::new(area.x, area.y + pitch, area.w, ROW_H);
            ui.p.text("Loading your apps…", Rect::new(r.x + 12.0, r.y, r.w, r.h), &TextStyle::new(12.0, FAINT));
        }
        ui.p.pop_clip();
        ui.interactive = was_live;
        if let Some((name, path)) = chosen {
            if let Some(slot) = self.radial_slot.take() {
                // an app for a slice of the radial menu
                let name = if path == "browser" { "Browser".to_string() } else { name.replace('|', " ") };
                let mut apps = self.cfg.radial.apps.clone();
                apps.resize(16, String::new());
                if let Some(a) = apps.get_mut(slot) {
                    *a = format!("{name}|{}", path.replace('|', " "));
                }
                put(ui, "radial", "apps", list_value(&apps));
                self.picker = false;
                self.focus = Focus::None;
                ui.fx.keyboard_focus = Some(false);
                return;
            }
            self.combo_path = path.replace('|', " ");
            self.combo_label = if path == "browser" { String::new() } else { name };
            let shown = self.combo_path.clone();
            self.combo_target.set(&shown);
            self.picker = false;
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }
    }

    /// Settings → Radial: the radial menu (Win+M): on or off, the taskbar option and the 16 apps.
    fn radial(&mut self, ui: &mut Ui, body: Rect) {
        let accent = ui.accent;
        if self.apps_started && !self.apps_loaded {
            match self.apps.lock().ok().and_then(|mut g| g.take()) {
                Some(v) => {
                    self.app_list = v;
                    self.apps_loaded = true;
                }
                None => ui.animate(),
            }
        }
        if self.picker && self.radial_slot.is_some() {
            self.picker_menu(ui, body, accent);
            return;
        }
        let r = self.cfg.radial.clone();
        toggle_row(ui, row_rect(body, 0), "Radial menu (Win+M)", r.enabled, "radial", "enabled");
        toggle_row(ui, row_rect(body, 1), "Hide the Windows taskbar", r.hide_taskbar, "radial", "hide_taskbar");
        toggle_row(ui, row_rect(body, 2), "Tuna dark look", r.tuna, "radial", "tuna");
        slider_row(ui, row_rect(body, 3), "Glass blur", r.blur, (0.0, 3.0), format!("{:.1}", r.blur), "radial", "blur");
        slider_row(
            ui,
            row_rect(body, 4),
            "Glassiness",
            r.glass,
            (0.0, 1.0),
            format!("{:.0}%", r.glass * 100.0),
            "radial",
            "glass",
        );
        let row = row_rect(body, 5);
        ui.p.text(
            "Pick an app for each slice. The inner ring comes first; both run clockwise from the top.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, palette::TEXT_DIM).wrap(),
        );
        const POS: [&str; 8] =
            ["top", "top right", "right", "bottom right", "bottom", "bottom left", "left", "top left"];
        let mut apps = r.apps.clone();
        apps.resize(16, String::new());
        for i in 0..16 {
            let row = row_rect(body, 6 + i);
            label_row(ui, row, &format!("{} \u{b7} {}", if i < 8 { "Inner" } else { "Outer" }, POS[i % 8]));
            let item = apps[i].trim();
            let name = item.split_once('|').map_or(item, |(n, _)| n.trim());
            let choose = Rect::new(row.right() - 36.0 - 8.0 - 96.0, row.y + 2.0, 96.0, row.h - 4.0);
            let x = row.x + 190.0;
            let (shown, color) = if item.is_empty() {
                ("Empty", FAINT)
            } else if name.is_empty() {
                (item, palette::TEXT_DIM)
            } else {
                (name, palette::TEXT_DIM)
            };
            ui.p.text(
                &crate::util::one_line(shown),
                Rect::new(x, row.y, (choose.x - 8.0 - x).max(10.0), row.h),
                &TextStyle::new(12.0, color),
            );
            if push(ui, choose, "Choose", Some(Icon::Grid), ButtonStyle::filled(Color::white(0.10))) {
                self.radial_slot = Some(i);
                self.picker = true;
                self.scroll = 0.0;
                self.pick_scroll = 0.0;
                self.focus = Focus::None;
                ui.fx.keyboard_focus = Some(false);
                self.load_apps();
            }
            if !item.is_empty() {
                let rm = Rect::new(row.right() - 38.0, row.y + 4.0, 28.0, row.h - 8.0);
                if ui.icon_button(rm, Icon::Close, ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM)) {
                    let mut next = apps.clone();
                    next[i].clear();
                    put(ui, "radial", "apps", list_value(&next));
                    self.say_undo("App removed", vec![("radial".into(), "apps".into(), list_value(&apps))]);
                }
            }
        }
    }

    fn gemini(&mut self, ui: &mut Ui, body: Rect) {
        let _accent = ui.accent;

        let row = row_rect(body, 0);
        label(ui, row, "API key");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        let hint = if self.has_key { "Saved. Paste a new key to replace it" } else { "Paste your key (AIza…)" };
        if field_box(ui, &mut self.key, field, hint, self.focus == Focus::Key) {
            self.focus = Focus::Key;
            ui.fx.keyboard_focus = Some(true);
        }
        let can = !self.key.is_empty();
        let style = if can { ButtonStyle::inverted() } else { ButtonStyle::filled(Color::white(0.08)).fg(FAINT) };
        if push(ui, save, "Save", None, style) && can {
            let bus = ui.bus.clone();
            self.save_key(&bus);
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        let row = row_rect(body, 1);
        label(ui, row, "Model");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        if field_box(ui, &mut self.model, field, "gemini-4-hydrogen", self.focus == Focus::Model) {
            self.focus = Focus::Model;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, save, "Save", None, ButtonStyle::inverted()) {
            let v = self.model.text().trim().to_string();
            if !v.is_empty() {
                put(ui, "gemini", "model", toml_str(&v));
                self.say("Model saved", true);
            }
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        let row = row_rect(body, 2);
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(row.x, row.y + 2.0, 170.0, row.h - 4.0), "Get a free key", Some(Icon::Link), style) {
            shell_open("https://aistudio.google.com/apikey");
        }
        if self.has_key
            && push(
                ui,
                Rect::new(row.x + 178.0, row.y + 2.0, 150.0, row.h - 4.0),
                "Remove saved key",
                Some(Icon::Trash),
                style,
            )
        {
            self.ask_remove(SavedKey::Gemini);
        }

        let row = row_rect(body, 3);
        label(ui, row, "Groq key");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        let hint = if self.has_gkey {
            "Saved. Paste new keys to replace them (several: separate with commas)"
        } else {
            "Paste your key (gsk_\u{2026}); several keys: separate with commas"
        };
        if field_box(ui, &mut self.gkey, field, hint, self.focus == Focus::GKey) {
            self.focus = Focus::GKey;
            ui.fx.keyboard_focus = Some(true);
        }
        let can = !self.gkey.is_empty();
        let style = if can { ButtonStyle::inverted() } else { ButtonStyle::filled(Color::white(0.08)).fg(FAINT) };
        if push(ui, save, "Save", None, style) && can {
            self.save_gkey();
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        let row = row_rect(body, 4);
        label(ui, row, "Groq model");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        if field_box(ui, &mut self.gmodel, field, "openai/gpt-oss-20b", self.focus == Focus::GModel) {
            self.focus = Focus::GModel;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, save, "Save", None, ButtonStyle::inverted()) {
            let v = self.gmodel.text().trim().to_string();
            if !v.is_empty() {
                put(ui, "gemini", "groq_model", toml_str(&v));
                self.say("Groq model saved", true);
            }
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        let row = row_rect(body, 5);
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(row.x, row.y + 2.0, 190.0, row.h - 4.0), "Get a free Groq key", Some(Icon::Link), style) {
            shell_open("https://console.groq.com/keys");
        }
        if self.has_gkey
            && push(
                ui,
                Rect::new(row.x + 198.0, row.y + 2.0, 170.0, row.h - 4.0),
                "Remove Groq key",
                Some(Icon::Trash),
                style,
            )
        {
            self.ask_remove(SavedKey::Groq);
        }

        // the order Siri asks its services in (the arrows move one earlier or later)
        let row = row_rect(body, 6);
        let ids = self.cfg.gemini.order_ids();
        if let Some(next) =
            order_row(ui, Rect::new(row.x, row.y + 2.0, row.w, row.h - 4.0), &ids, &crate::config::AI_SERVICES, 5)
        {
            put(ui, "gemini", "order", list_value(&next));
        }
        let row = row_rect(body, 7);
        ui.p.text(
            "Siri asks them in this order (OR = OpenRouter); if one is busy, the next answers. Keys stay on this PC.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );

        let row = row_rect(body, 8);
        label(ui, row, "Web search key");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        let hint = if self.has_tkey {
            "Saved. Paste a new key to replace it"
        } else {
            "Paste your Tavily key (tvly-\u{2026})"
        };
        if field_box(ui, &mut self.tkey, field, hint, self.focus == Focus::TKey) {
            self.focus = Focus::TKey;
            ui.fx.keyboard_focus = Some(true);
        }
        let can = !self.tkey.is_empty();
        let style = if can { ButtonStyle::inverted() } else { ButtonStyle::filled(Color::white(0.08)).fg(FAINT) };
        if push(ui, save, "Save", None, style) && can {
            self.save_tkey();
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }

        let row = row_rect(body, 9);
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(row.x, row.y + 2.0, 200.0, row.h - 4.0), "Get a free Tavily key", Some(Icon::Link), style)
        {
            shell_open("https://app.tavily.com");
        }
        if self.has_tkey
            && push(
                ui,
                Rect::new(row.x + 208.0, row.y + 2.0, 180.0, row.h - 4.0),
                "Remove Tavily key",
                Some(Icon::Trash),
                style,
            )
        {
            self.ask_remove(SavedKey::Tavily);
        }

        let row = row_rect(body, 10);
        ui.p.text(
            "Siri searches the web with Tavily. When its free credits run out, gpt-oss-120b searches with Groq instead.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );

        toggle_row(
            ui,
            row_rect(body, 11),
            "Let Siri see your screen",
            self.cfg.gemini.see_screen,
            "gemini",
            "see_screen",
        );
        let row = row_rect(body, 12);
        ui.p.text(
            "Siri looks at your screen only when a question is about it, or when you press the screen button in the bar.",Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );

        // Cloudflare Workers AI: account ID and API token in one box
        let row = row_rect(body, 13);
        label(ui, row, "Cloudflare");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        let hint = if self.has_cfkey {
            "Saved. Paste new ones to replace them"
        } else {
            "Account ID, a space, then your API token"
        };
        if field_box(ui, &mut self.cfkey, field, hint, self.focus == Focus::CfKey) {
            self.focus = Focus::CfKey;
            ui.fx.keyboard_focus = Some(true);
        }
        let can = !self.cfkey.is_empty();
        let style = if can { ButtonStyle::inverted() } else { ButtonStyle::filled(Color::white(0.08)).fg(FAINT) };
        if push(ui, save, "Save", None, style) && can {
            self.save_cfkey();
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }
        let row = row_rect(body, 14);
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(
            ui,
            Rect::new(row.x, row.y + 2.0, 210.0, row.h - 4.0),
            "Open Cloudflare dashboard",
            Some(Icon::Link),
            style,
        ) {
            shell_open("https://dash.cloudflare.com/profile/api-tokens");
        }
        if self.has_cfkey
            && push(
                ui,
                Rect::new(row.x + 218.0, row.y + 2.0, 190.0, row.h - 4.0),
                "Remove Cloudflare key",
                Some(Icon::Trash),
                style,
            )
        {
            self.ask_remove(SavedKey::Cloudflare);
        }
        let row = row_rect(body, 15);
        ui.p.text(
            "Free: 10,000 neurons a day. Siri asks Cloudflare (gpt-oss) when Groq is busy or used up.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );

        // OpenRouter: one key for its free model and a paid one
        let row = row_rect(body, 16);
        label(ui, row, "OpenRouter key");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        let hint =
            if self.has_orkey { "Saved. Paste a new key to replace it" } else { "Paste your key (sk-or-\u{2026})" };
        if field_box(ui, &mut self.orkey, field, hint, self.focus == Focus::OrKey) {
            self.focus = Focus::OrKey;
            ui.fx.keyboard_focus = Some(true);
        }
        let can = !self.orkey.is_empty();
        let style = if can { ButtonStyle::inverted() } else { ButtonStyle::filled(Color::white(0.08)).fg(FAINT) };
        if push(ui, save, "Save", None, style) && can {
            self.save_orkey();
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }
        let row = row_rect(body, 17);
        label(ui, row, "OpenRouter paid model");
        let save = Rect::new(row.right() - 84.0, row.y + 2.0, 74.0, row.h - 4.0);
        let field = Rect::new(save.x - 8.0 - 250.0, row.y + 2.0, 250.0, row.h - 4.0);
        if field_box(ui, &mut self.ormodel, field, "anthropic/claude-haiku-5.5", self.focus == Focus::OrModel) {
            self.focus = Focus::OrModel;
            ui.fx.keyboard_focus = Some(true);
        }
        if push(ui, save, "Save", None, ButtonStyle::inverted()) {
            let v = self.ormodel.text().trim().to_string();
            if !v.is_empty() {
                put(ui, "gemini", "or_model", toml_str(&v));
                self.say("Paid model saved", true);
            }
            self.focus = Focus::None;
            ui.fx.keyboard_focus = Some(false);
        }
        let row = row_rect(body, 18);
        let style = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
        if push(ui, Rect::new(row.x, row.y + 2.0, 200.0, row.h - 4.0), "Get an OpenRouter key", Some(Icon::Link), style)
        {
            shell_open("https://openrouter.ai/keys");
        }
        if self.has_orkey
            && push(
                ui,
                Rect::new(row.x + 208.0, row.y + 2.0, 190.0, row.h - 4.0),
                "Remove OpenRouter key",
                Some(Icon::Trash),
                style,
            )
        {
            self.ask_remove(SavedKey::OpenRouter);
        }
        let row = row_rect(body, 19);
        ui.p.text(
            "OR free: Nemotron 3.5 Lightning ($0; 50 a day, 1,000 once you have bought $10 of credit). OR paid: spends your credit.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );

        // p591: Siri may run commands on the PC, each one only after Allow is pressed on it
        toggle_row(
            ui,
            row_rect(body, 20.6),
            "Let Siri run commands",
            self.cfg.gemini.run_commands,
            "gemini",
            "run_commands",
        );
        let row = row_rect(body, 21.6);
        ui.p.text(
            "Siri shows you each command first and runs it only when you press Allow.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );

        // p604: which orb Siri listens with
        toggle_row(
            ui,
            row_rect(body, 23.2),
            "Siri orb style: glass wave",
            self.cfg.launcher.siri_orb_alt,
            "launcher",
            "siri_orb_alt",
        );
        let row = row_rect(body, 24.2);
        ui.p.text(
            "A glass ball half full of light; as you talk its surface rolls into a rainbow wave. Off: the classic orb.",
            Rect::new(row.x + 10.0, row.y, row.w - 20.0, row.h),
            &TextStyle::new(11.5, FAINT).wrap(),
        );
    }
}
