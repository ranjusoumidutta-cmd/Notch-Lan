//! Windows notifications in the notch.
//!
//! Uses the Windows notification listener (`UserNotificationListener`): when
//! a toast arrives, the notch peeks with the app, title and text, and the tab
//! keeps a short history. The list is checked every second and a half while
//! the module is on; nothing else runs.
//!
//! Windows must allow it: Settings → Privacy & security → Notifications
//! ("Notification access"). The tab says what Windows answered.

use std::any::Any;
use std::collections::HashSet;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::Duration;

use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

use super::widgets::{row_id, scroll, Rows};
use super::{Cx, Module, ModuleId, Peek, Trailing};
use crate::bus::Bus;
use crate::gfx::{Icon, TextStyle};
use crate::ui::{ButtonStyle, Ui};
use crate::util::{first_chars, palette, Color, Rect};

/// Where Windows lets apps read notifications.
const ACCESS_PAGE: &str = "ms-settings:privacy-notifications";
const ID: ModuleId = "notifications";
const POLL: Duration = Duration::from_millis(2000);
const MAX_KEPT: usize = 30;
const ROW_H: f32 = 46.0;
const CHECKING: &str = "Checking access…";
const HEADER_H: f32 = 34.0;
const LIST_H: f32 = 4.0 * ROW_H;
/// Clear: how long one row takes to go into the notch, and the delay between rows.
const CLEAR_SECS: f32 = 0.42;
const CLEAR_STAGGER: f32 = 0.05;

#[derive(Clone, Debug)]
struct Note {
    app: String,
    title: String,
    body: String,
}

enum NMsg {
    New(Note),
    /// What Windows said about notification access.
    Access(String, bool),
}

pub struct Notifications {
    quit: Option<Sender<()>>,
    items: Vec<Note>,
    status: String,
    allowed: bool,
    scroll: f32,
    /// When the Clear animation started (Alcove).
    clearing: Option<std::time::Instant>,
    /// What Clear took away, for a moment.
    undo: super::Undo<Note>,
    rows: Rows,
}

impl Notifications {
    pub fn new() -> Self {
        Self {
            quit: None,
            items: Vec::new(),
            status: CHECKING.into(),
            allowed: false,
            scroll: 0.0,
            clearing: None,
            undo: super::Undo::new(),
            rows: Rows::default(),
        }
    }

    /// Windows answered, and does not let the app read notifications.
    fn blocked(&self) -> bool {
        !self.allowed && self.status != CHECKING
    }

    /// The line of the empty page.
    fn empty_text(&self) -> &'static str {
        if self.allowed {
            "No notifications yet"
        } else if self.blocked() {
            "Windows doesn't let this app read notifications"
        } else {
            CHECKING
        }
    }

    /// Empty the list; "Undo" stands in Clear's place for a moment.
    fn clear(&mut self, now: std::time::Instant) {
        self.undo.keep(now, std::mem::take(&mut self.items));
        self.scroll = 0.0;
    }

    /// Put the cleared notices back, behind any that came since.
    fn put_back(&mut self, now: std::time::Instant) {
        self.items.append(&mut self.undo.take(now));
        self.items.truncate(MAX_KEPT);
    }
}

impl Module for Notifications {
    fn id(&self) -> ModuleId {
        ID
    }
    fn title(&self) -> &str {
        "Notifications"
    }
    fn icon(&self) -> Icon {
        Icon::Bell
    }

    fn start(&mut self, cx: &mut Cx) {
        let (tx, rx) = channel::<()>();
        let bus = cx.bus.clone();
        let _ = std::thread::Builder::new().name("notifications".into()).spawn(move || worker(rx, bus));
        self.quit = Some(tx);
    }

    fn stop(&mut self) {
        if let Some(tx) = self.quit.take() {
            let _ = tx.send(());
        }
        self.items.clear();
        self.undo = super::Undo::new();
    }

    fn next_tick(&self) -> Option<std::time::Instant> {
        self.undo.until()
    }

    fn on_tick(&mut self, cx: &mut Cx) {
        self.undo.expire(cx.now);
    }

    fn on_message(&mut self, msg: Box<dyn Any + Send>, cx: &mut Cx) {
        let Ok(m) = msg.downcast::<NMsg>() else { return };
        match *m {
            NMsg::Access(text, ok) => {
                self.status = text;
                self.allowed = ok;
            }
            NMsg::New(n) => {
                let title = if n.title.is_empty() { n.app.clone() } else { n.title.clone() };
                let sub = match (n.title.is_empty(), n.body.is_empty()) {
                    (true, _) => first_chars(&n.body, 240),
                    (false, true) => n.app.clone(),
                    (false, false) => first_chars(&format!("{} · {}", n.app, n.body), 240),
                };
                // the message itself under the name; the count of kept notices as a red badge
                // (p614: more of it than there is room for: it fades out)
                let body = if n.body.is_empty() { sub } else { first_chars(&n.body, 240) };
                let count = (self.items.len() + 1).min(9).to_string();
                cx.fx.peek(
                    Peek::new(Icon::Bell, palette::ORANGE, first_chars(&title, 120), body)
                        .key("notify")
                        .trailing(Trailing::Text(count, palette::RED))
                        .duration_ms(5500)
                        .page(ID),
                );
                self.items.insert(0, n);
                self.items.truncate(MAX_KEPT);
            }
        }
        cx.fx.redraw = true;
    }

    fn has_page(&self) -> bool {
        true
    }

    fn page_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn page_height(&self, _w: f32) -> f32 {
        if crate::ui::look_alcove() {
            return 40.0 + 3.0 * 66.0;
        }
        HEADER_H + 12.0 + LIST_H
    }

    fn draw_page(&mut self, ui: &mut Ui, r: Rect) {
        if crate::ui::look_alcove() {
            return self.draw_alcove(ui, r);
        }
        let head = Rect::new(r.x, r.y, r.w, HEADER_H);
        ui.p.icon(Icon::Bell, Rect::new(head.x + 2.0, head.cy() - 9.0, 18.0, 18.0), palette::TEXT_DIM);
        let clear = Rect::new(head.right() - 78.0, head.y + 3.0, 78.0, 28.0);
        ui.p.text(
            &self.status,
            Rect::new(
                head.x + 28.0,
                head.y,
                (clear.x - head.x - 36.0 - if self.items.is_empty() { 0.0 } else { 84.0 }).max(0.0),
                head.h,
            ),
            &TextStyle::new(12.5, if self.allowed { palette::TEXT } else { palette::ORANGE }).medium(),
        );
        let undo = self.undo.offered(ui.now);
        if undo && super::undo_pill(ui, clear) {
            self.put_back(ui.now);
        }
        if !self.items.is_empty() {
            // how full the kept list is
            let fill = self.items.len() as f32 / MAX_KEPT as f32;
            ui.ticks(Rect::new(clear.x - 12.0 - 72.0, head.cy() - 5.0, 72.0, 10.0), fill, Color::white(0.85));
            let quiet = ButtonStyle::filled(Color::white(0.08)).fg(palette::TEXT_DIM);
            if !undo && ui.pill_button(clear, "Clear", None, quiet) {
                self.clear(ui.now);
            }
        }

        let area = Rect::new(r.x, head.bottom() + 12.0, r.w, LIST_H);
        if self.items.is_empty() {
            ui.empty_state(area, Icon::Bell, self.empty_text());
            let quiet = ButtonStyle::filled(Color::white(0.1));
            if self.blocked()
                && ui.pill_button(
                    Rect::centered(area.cx(), area.cy() + 50.0, 180.0, 30.0),
                    "Open Windows settings",
                    None,
                    quiet,
                )
            {
                crate::sys::shell_open(ACCESS_PAGE);
            }
            return;
        }
        let all = self.items.len() as f32 * ROW_H;
        let off = scroll(ui, area, &mut self.scroll, all);
        self.place(ui, ROW_H);
        ui.p.push_scroll_clip(area, off, all - area.h - off);
        let base = ui.p.alpha;
        for (i, n) in self.items.iter().enumerate() {
            let (y, shows) = self.rows.at(i);
            let row = Rect::new(area.x, area.y + y - off, area.w, ROW_H - 6.0);
            if row.bottom() < area.y || row.y > area.bottom() {
                continue;
            }
            ui.p.alpha = base * shows;
            ui.row_bg(row, false, None);
            ui.p.icon(Icon::Bell, Rect::new(row.x + 12.0, row.cy() - 8.0, 16.0, 16.0), palette::ORANGE);
            let tx = row.x + 38.0;
            let tw = (row.w - 50.0).max(0.0);
            let head_line = if n.title.is_empty() { n.app.clone() } else { n.title.clone() };
            ui.p.text(&head_line, Rect::new(tx, row.y + 4.0, tw, 17.0), &TextStyle::new(13.0, palette::TEXT).medium());
            let sub = if n.title.is_empty() { n.body.clone() } else { format!("{} · {}", n.app, n.body) };
            ui.p.text(&sub, Rect::new(tx, row.y + 21.0, tw, 15.0), &TextStyle::new(11.5, palette::TEXT_FAINT));
        }
        ui.p.alpha = base;
        ui.p.pop_clip();
    }
}

impl Notifications {
    /// Every notice in its place: a new one comes in at the top and the others make room.
    fn place(&mut self, ui: &mut Ui, pitch: f32) {
        let items = &self.items;
        self.rows.place(ui, items.len(), pitch, |i| row_id(&(&items[i].app, &items[i].title, &items[i].body)));
    }

    /// Alcove: each notification is a soft bubble with the app's first letter on a coloured tile.
    fn draw_alcove(&mut self, ui: &mut Ui, r: Rect) {
        let (head, body) = r.split_top(32.0, 8.0);
        let note = if self.items.is_empty() { String::new() } else { format!("{}", self.items.len()) };
        crate::alcove::title(ui, head, Icon::Bell, palette::ORANGE, "Notifications", &note);
        // Clear: every row is drawn into the notch, one after the other, then the list is emptied
        let sweep = self.clearing.map(|t0| ui.now.saturating_duration_since(t0).as_secs_f32());
        if let Some(el) = sweep {
            if el > CLEAR_SECS + CLEAR_STAGGER * 8.0 || crate::anim::still() {
                self.clear(ui.now);
                self.clearing = None;
                ui.animate();
                return;
            }
            ui.animate();
        }
        let undo = self.undo.offered(ui.now) && sweep.is_none();
        if undo && super::undo_chip(ui, head) {
            self.put_back(ui.now);
        }
        if !self.items.is_empty() && sweep.is_none() && !undo {
            let cw = crate::alcove::chip_w(ui, "Clear", Some(Icon::Trash));
            if crate::alcove::chip(
                ui,
                Rect::new(head.right() - cw, head.y + 2.0, cw, 28.0),
                "Clear",
                Some(Icon::Trash),
                false,
            ) {
                self.clearing = Some(ui.now);
                ui.animate();
                return;
            }
        }
        if self.items.is_empty() {
            crate::alcove::empty(ui, body, Icon::Bell, self.empty_text());
            if self.blocked() {
                let label = "Open Windows settings";
                let w = crate::alcove::chip_w(ui, label, None);
                let b = Rect::centered(body.cx(), body.cy() + 56.0, w, 28.0);
                if crate::alcove::chip(ui, b, label, None, false) {
                    crate::sys::shell_open(ACCESS_PAGE);
                }
            }
            return;
        }
        let pitch = 66.0;
        let all = self.items.len() as f32 * pitch;
        let off = scroll(ui, body, &mut self.scroll, all);
        self.place(ui, pitch);
        ui.p.push_scroll_clip(body, off, all - body.h - off);
        // the notch is just above the page: that is where the rows go
        let (nx, ny) = (body.cx(), body.y - 30.0);
        for (i, n) in self.items.iter().enumerate() {
            let (y, shows) = self.rows.at(i);
            let row = Rect::new(body.x, body.y + y - off, body.w, pitch - 8.0);
            if row.bottom() < body.y || row.y > body.bottom() {
                continue;
            }
            let base = ui.p.alpha;
            ui.p.alpha = base * shows;
            let mut saved = None;
            if let Some(el) = sweep {
                let u = ((el - i.min(8) as f32 * CLEAR_STAGGER) / CLEAR_SECS).clamp(0.0, 1.0);
                if u > 0.0 {
                    // slow to start, then pulled in: smaller and smaller toward the notch, fading at the end
                    let e = u * u;
                    saved = Some(ui.p.push_scale(1.0 - e, nx, ny));
                    ui.p.alpha = base * shows * (1.0 - crate::anim::smoothstep(0.6, 1.0, u));
                }
            }
            let hover = sweep.is_none() && ui.hovered(row) && ui.hovered(body);
            // (p606: each one is its own soft card, as Apple's)
            let lit = ui.light(crate::ui::rect_key(row, "note-row"), hover);
            ui.p.fill_rounded(row, 18.0, Color::white(0.07 + 0.05 * lit));
            // a rounded tile with the first letter, the name in bold, the message under it
            let av = Rect::centered(row.x + 30.0, row.cy(), 42.0, 42.0);
            ui.p.fill_rounded(av, 11.0, Color::white(0.13));
            let who = if n.title.is_empty() { &n.app } else { &n.title };
            let letter: String = who.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            ui.p.text(&letter, av, &TextStyle::new(18.0, Color::white(0.95)).semibold().center());
            let tx = av.right() + 14.0;
            let tw = (row.right() - tx - 16.0).max(0.0);
            ui.p.text(who, Rect::new(tx, row.y + 6.0, tw, 22.0), &TextStyle::new(15.0, Color::white(1.0)).semibold());
            let sub = if n.title.is_empty() { n.body.clone() } else { format!("{} \u{b7} {}", n.app, n.body) };
            ui.p.text(&sub, Rect::new(tx, row.y + 29.0, tw, 20.0), &TextStyle::new(13.0, palette::TEXT_DIM));
            if let Some(prev) = saved {
                ui.p.pop_local(prev);
            }
            ui.p.alpha = base;
        }
        ui.p.pop_clip();
    }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

fn worker(rx: std::sync::mpsc::Receiver<()>, bus: Bus) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let listener = match UserNotificationListener::Current() {
        Ok(l) => l,
        Err(e) => {
            bus.to_module(ID, NMsg::Access(format!("Notifications aren't available here ({e})"), false));
            return;
        }
    };
    let allowed = |l: &UserNotificationListener| {
        l.GetAccessStatus().is_ok_and(|s| s == UserNotificationListenerAccessStatus::Allowed)
    };
    // asks once (Windows may show its own prompt), then only re-checks
    let first = listener.RequestAccessAsync().and_then(|op| op.join());
    let mut was_allowed = matches!(&first, Ok(s) if *s == UserNotificationListenerAccessStatus::Allowed);
    match first {
        Ok(_) if was_allowed => bus.to_module(ID, NMsg::Access("Showing Windows notifications".into(), true)),
        Ok(_) => bus.to_module(ID, NMsg::Access("Notification access is off".into(), false)),
        Err(e) => bus.to_module(ID, NMsg::Access(format!("Windows refused notification access ({e})"), false)),
    }

    let mut seen: HashSet<u32> = HashSet::new();
    let mut primed = false;
    loop {
        let ok = allowed(&listener);
        if ok != was_allowed {
            was_allowed = ok;
            let text = if ok { "Showing Windows notifications" } else { "Notification access is off" };
            bus.to_module(ID, NMsg::Access(text.into(), ok));
        }
        if ok {
            if let Ok(list) = listener.GetNotificationsAsync(NotificationKinds::Toast).and_then(|op| op.join()) {
                let mut current = HashSet::new();
                for i in 0..list.Size().unwrap_or(0) {
                    let Ok(item) = list.GetAt(i) else { continue };
                    let id = item.Id().unwrap_or(0);
                    current.insert(id);
                    // the first pass only learns what is already there
                    if primed && !seen.contains(&id) {
                        if let Some(note) = read(&item) {
                            bus.to_module(ID, NMsg::New(note));
                        }
                    }
                }
                seen = current;
                primed = true;
            }
        }
        match rx.recv_timeout(POLL) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => return,
        }
    }
}

fn read(n: &UserNotification) -> Option<Note> {
    let app = n.AppInfo().ok()?.DisplayInfo().ok()?.DisplayName().ok()?.to_string();
    let visual = n.Notification().ok()?.Visual().ok()?;
    let binding = visual.GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?).ok()?;
    let texts = binding.GetTextElements().ok()?;
    let mut lines: Vec<String> = Vec::new();
    for i in 0..texts.Size().ok()? {
        if let Ok(t) = texts.GetAt(i).and_then(|t| t.Text()) {
            let s = t.to_string();
            if !s.trim().is_empty() {
                lines.push(s.trim().to_string());
            }
        }
    }
    let title = lines.first().cloned().unwrap_or_default();
    let body = lines.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
    if title.is_empty() && body.is_empty() {
        return None;
    }
    Some(Note { app, title, body })
}
