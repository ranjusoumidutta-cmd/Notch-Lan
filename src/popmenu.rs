//! p612: the app's own right-click menu, for the places that still opened Windows' plain grey one (the notch, its icon in
//! the taskbar, the hidden tray icons): the glass, the rows and the corners of the dock's and the widgets' menus, with
//! sub-menus, check marks and symbols.
//!
//! `track` waits for the choice as Windows' own `TrackPopupMenuEx` does (the app's messages are served meanwhile), so it is
//! called in the same places: outside the app's borrow. It behaves as a Mac's menu: a row lights at once, a sub-menu opens
//! beside its row and stays while the pointer is on its way to it, the arrows, Home, End, Return, Esc and first letters
//! work, a chosen row blinks once, and a press anywhere else closes everything. Nothing of it is left once it is closed.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_LEFT, VK_RBUTTON, VK_RETURN, VK_RIGHT,
    VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::anim::Spring;
use crate::desk::menu::{glass, group, lit, words_on, COME, GLOW, GO, IN, PAD, RAD, SMALL, WORDS};
use crate::gfx::{Gfx, Icon, Painter, Res};
use crate::host::Host;
use crate::motion::Scroll;
use crate::util::{Color, Rect};
use crate::window::{with_app, WM_APP_FRAME};

const CLASS: PCWSTR = w!("DynamicNotch.PopMenu");
/// While it is open: has something else been pressed, and is a sub-menu due?
const T_WATCH: usize = 1;
/// The room round a menu for its shadow (dips).
const ROOM: f32 = 22.0;
/// How long the pointer rests on a row before its sub-menu opens, and how long a sub-menu waits for a pointer on its way
/// to it (seconds).
const OPEN_AFTER: f32 = 0.09;
const WAIT_FOR: f32 = 0.35;
/// The blink of a chosen row: dark, then lit again (seconds each).
pub const BLINK: f32 = 0.055;

/// A row of a menu, or (`sep`) the gap between two groups.
#[derive(Clone, Default)]
pub struct Item {
    pub id: u32,
    pub label: String,
    pub icon: Option<Icon>,
    /// Some: it can be on or off, and is.
    pub check: Option<bool>,
    /// It can lose something: red under the pointer.
    pub red: bool,
    pub kids: Vec<Item>,
    pub sep: bool,
}

impl Item {
    pub fn row(id: u32, label: &str, icon: Icon) -> Self {
        Self { id, label: label.to_string(), icon: Some(icon), ..Default::default() }
    }

    pub fn tick(id: u32, label: &str, on: bool) -> Self {
        Self { id, label: label.to_string(), check: Some(on), ..Default::default() }
    }

    pub fn sub(label: &str, icon: Icon, kids: Vec<Item>) -> Self {
        Self { label: label.to_string(), icon: Some(icon), kids, ..Default::default() }
    }

    pub fn gap() -> Self {
        Self { sep: true, ..Default::default() }
    }

    pub fn red(mut self) -> Self {
        self.red = true;
        self
    }
}

/// Where the rows are.
mod plan {
    use super::{Item, IN, PAD, WORDS};
    use crate::util::Rect;

    /// A row's height: closer than in the dock's menu, as this one is long; still an easy target.
    pub const LINE: f32 = 28.0;

    /// The width words take at the rows' size (13.5), near enough and never too little.
    pub fn words_w(s: &str) -> f32 {
        s.chars()
            .map(|c| match c {
                'i' | 'j' | 'l' | '\'' | '.' | ',' | ':' | '|' => 4.0,
                'f' | 'r' | 't' | ' ' | '(' | ')' | '-' => 5.4,
                'm' | 'w' | 'M' | 'W' | '\u{2026}' => 12.4,
                c if c.is_ascii_uppercase() => 9.6,
                c if c.is_ascii() => 8.0,
                _ => 13.5,
            })
            .sum()
    }

    /// A menu laid out: each row (a gap: an empty one) and each group, from the menu's corner, and its whole size.
    pub struct Plan {
        pub rows: Vec<Rect>,
        pub groups: Vec<Rect>,
        pub w: f32,
        pub h: f32,
    }

    pub fn plan(items: &[Item]) -> Plan {
        let widest = items.iter().map(|i| words_w(&i.label) + if i.kids.is_empty() { 0.0 } else { 16.0 });
        let w = (widest.fold(0.0, f32::max) + WORDS + 2.0 * PAD + 22.0).clamp(200.0, 360.0).round();
        let (mut rows, mut groups) = (Vec::with_capacity(items.len()), Vec::new());
        let (mut y, mut top, mut n) = (PAD + IN, PAD, 0);
        for it in items {
            if it.sep {
                rows.push(Rect::new(0.0, 0.0, 0.0, 0.0));
                if n > 0 {
                    groups.push(Rect::new(PAD, top, w - 2.0 * PAD, y + IN - top));
                    top = y + IN + PAD;
                    y = top + IN;
                    n = 0;
                }
                continue;
            }
            rows.push(Rect::new(PAD + 4.0, y, w - 2.0 * PAD - 8.0, LINE));
            y += LINE;
            n += 1;
        }
        if n > 0 {
            groups.push(Rect::new(PAD, top, w - 2.0 * PAD, y + IN - top));
            top = y + IN + PAD;
        }
        Plan { rows, groups, w, h: top }
    }

    /// A pointer going from `a` to `b` is on its way to the edge from `c` to `d` (it stays inside the triangle they make).
    pub fn heading(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) -> bool {
        let side = |p: (f32, f32), q: (f32, f32)| (q.0 - p.0) * (b.1 - p.1) - (q.1 - p.1) * (b.0 - p.0);
        let (x, y, z) = (side(a, c), side(c, d), side(d, a));
        a != b && ((x >= 0.0 && y >= 0.0 && z >= 0.0) || (x <= 0.0 && y <= 0.0 && z <= 0.0))
    }

    /// The next row from `at` by `d` (1 down, -1 up), over the gaps and round the ends.
    pub fn next(items: &[Item], at: Option<usize>, d: i32) -> Option<usize> {
        let n = items.len() as i32;
        let mut i = at.map_or(if d > 0 { -1 } else { n }, |i| i as i32);
        for _ in 0..n {
            i = (i + d).rem_euclid(n);
            if !items[i as usize].sep {
                return Some(i as usize);
            }
        }
        None
    }

    /// The next row after `at` that begins with `c`, round the end.
    pub fn letter(items: &[Item], at: Option<usize>, c: char) -> Option<usize> {
        let n = items.len();
        let from = at.map_or(0, |i| i + 1);
        (0..n).map(|k| (from + k) % n).find(|&i| {
            !items[i].sep && items[i].label.chars().next().is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn list() -> Vec<Item> {
            let r = |s: &str| Item { label: s.into(), ..Default::default() };
            vec![r("Open"), r("Ask"), Item::gap(), r("Hide"), r("Quit")]
        }

        #[test]
        fn rows_lie_in_their_groups() {
            let p = plan(&list());
            assert_eq!((p.rows.len(), p.groups.len()), (5, 2));
            for (i, g) in [(0, 0), (1, 0), (3, 1), (4, 1)] {
                let (r, g) = (p.rows[i], p.groups[g]);
                assert!(r.x >= g.x && r.y >= g.y && r.right() <= g.right() && r.bottom() <= g.bottom());
            }
            assert!(p.groups[0].bottom() < p.groups[1].y);
            assert_eq!(p.h, p.groups[1].bottom() + PAD);
        }

        #[test]
        fn no_rows_no_trouble() {
            let p = plan(&[]);
            assert!(p.rows.is_empty() && p.groups.is_empty() && p.h > 0.0);
            assert_eq!(next(&[], None, 1), None);
            assert_eq!(next(&[Item::gap()], None, 1), None);
            assert_eq!(letter(&[], None, 'a'), None);
        }

        #[test]
        fn the_keys_go_over_gaps_and_round() {
            let l = list();
            assert_eq!(next(&l, None, 1), Some(0));
            assert_eq!(next(&l, None, -1), Some(4));
            assert_eq!(next(&l, Some(1), 1), Some(3));
            assert_eq!(next(&l, Some(3), -1), Some(1));
            assert_eq!(next(&l, Some(4), 1), Some(0));
            assert_eq!(letter(&l, Some(0), 'q'), Some(4));
            assert_eq!(letter(&l, Some(4), 'O'), Some(0));
            assert_eq!(letter(&l, None, 'z'), None);
        }

        #[test]
        fn on_the_way_to_a_sub_menu() {
            let (c, d) = ((100.0, 0.0), (100.0, 200.0));
            assert!(heading((20.0, 50.0), (40.0, 70.0), c, d));
            assert!(!heading((20.0, 50.0), (10.0, 90.0), c, d));
            assert!(!heading((20.0, 50.0), (21.0, 120.0), c, d));
            assert!(!heading((20.0, 50.0), (20.0, 50.0), c, d));
        }
    }
}

/// One menu: the first, or a sub-menu beside the one before it.
struct Level {
    hwnd: HWND,
    host: Host,
    res: Res,
    items: Vec<Item>,
    plan: plan::Plan,
    /// How tall it shows (a list too long for the screen scrolls).
    view: f32,
    scroll: Scroll,
    /// Where it unfolds from (its own points).
    from: (f32, f32),
    show: Spring,
    sel: Option<usize>,
    last: usize,
    glow: Spring,
    beat_at: Option<Instant>,
}

struct Pop {
    /// Which call of `track` it belongs to.
    gen: u32,
    born: Instant,
    levels: Vec<Level>,
    /// The menus on their way out (a sub-menu that closed, or all of them).
    leaving: Vec<Level>,
    scale: f32,
    comp: Compositor,
    /// The row that was chosen, and when: it blinks, then `done` is set.
    chosen: Option<(u32, Instant)>,
    done: Option<u32>,
    /// The menu the keys go to.
    focus: usize,
    /// Where the pointer was, the row it rests on and since when.
    ptr: (i32, i32),
    rest: Option<(usize, usize, Instant)>,
    /// Since when a sub-menu waits for a pointer on its way to it.
    waits: Option<Instant>,
    back: HWND,
    still: bool,
}

thread_local! {
    static POP: RefCell<Option<Pop>> = const { RefCell::new(None) };
    static GEN: Cell<u32> = const { Cell::new(0) };
}

/// Shows `items` at the pointer and waits for the choice: its id, 0 for none. None: it could not be shown.
pub fn track(items: Vec<Item>) -> Option<u32> {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    // (a right-click on the taskbar's icon can come as two messages: the menu of the first one stays)
    let just =
        POP.with(|p| p.borrow().as_ref().is_some_and(|m| m.done.is_none() && m.born.elapsed().as_millis() < 400));
    if just {
        return Some(0);
    }
    clear();
    let gen = GEN.with(|g| {
        g.set(g.get().wrapping_add(1));
        g.get()
    });
    let shown = with_app(|a| {
        let (gfx, comp, size) = a.pop_kit();
        let pop = Pop::open(gfx, comp, items, pt, size, gen)?;
        let first = pop.levels[0].hwnd;
        POP.with(|p| *p.borrow_mut() = Some(pop));
        Some(first)
    })
    .flatten()?;
    unsafe {
        // (the keys go to it while it is open)
        let _ = SetForegroundWindow(shown);
        SetTimer(Some(shown), T_WATCH, 50, None);
        let mut msg = MSG::default();
        loop {
            let done = POP.with(|p| match p.borrow().as_ref() {
                Some(m) if m.gen == gen => m.done,
                // (another menu has taken its place)
                _ => Some(0),
            });
            if let Some(id) = done {
                return Some(id);
            }
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                // (the app is closing: its own loop must see it too)
                PostQuitMessage(msg.wParam.0 as i32);
                clear();
                return Some(0);
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Takes whatever is left of a menu away at once.
pub fn clear() {
    // (dropped outside the borrow: closing a window sends messages)
    let old = POP.with(|p| p.try_borrow_mut().ok().and_then(|mut p| p.take()));
    drop(old);
}

impl Pop {
    fn open(gfx: &Gfx, comp: Compositor, items: Vec<Item>, at: POINT, size: f32, gen: u32) -> Option<Pop> {
        let (area, dpi) = screen_at(at);
        let mut pop = Pop {
            gen,
            born: Instant::now(),
            levels: Vec::with_capacity(2),
            leaving: Vec::new(),
            scale: dpi * size,
            comp,
            chosen: None,
            done: None,
            focus: 0,
            ptr: (at.x, at.y),
            rest: None,
            waits: None,
            back: unsafe { GetForegroundWindow() },
            still: crate::quick::still(),
        };
        let px = |v: f32| (v * pop.scale).round() as i32;
        let plan = plan::plan(&items);
        let view = plan.h.min((area.bottom - area.top) as f32 / pop.scale - 12.0);
        // beside the pointer, turned round where the screen ends
        let (fx, x) = if at.x + px(plan.w + 4.0) <= area.right { (0.0, at.x) } else { (1.0, at.x - px(plan.w)) };
        let (fy, y) = if at.y + px(view + 4.0) <= area.bottom { (0.0, at.y) } else { (1.0, at.y - px(view)) };
        let (x, y) = (x.max(area.left + px(4.0)), y.max(area.top + px(4.0)));
        let from = (plan.w * fx, view * fy);
        let l = Level::new(gfx, &pop.comp, items, plan, view, (x, y), from, pop.scale, pop.still)?;
        pop.levels.push(l);
        Some(pop)
    }

    /// Opens the sub-menu of row `i` of menu `k` (`first`: with its first row chosen, for the keys).
    fn sub(&mut self, gfx: &Gfx, k: usize, i: usize, first: bool) {
        let open = self.levels.get(k + 1).is_some() && self.levels[k].last == i && self.levels[k].sel == Some(i);
        if !open {
            self.cut(k + 1);
            let Some(l) = self.levels.get(k) else { return };
            let kids = l.items[i].kids.clone();
            if kids.is_empty() {
                return;
            }
            let mut r = RECT::default();
            if unsafe { GetWindowRect(l.hwnd, &mut r) }.is_err() {
                return;
            }
            let (area, _) = screen_at(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
            let px = |v: f32| (v * self.scale).round() as i32;
            let plan = plan::plan(&kids);
            let view = plan.h.min((area.bottom - area.top) as f32 / self.scale - 12.0);
            let row = l.row(i);
            let (left, right) = (r.left + px(ROOM), r.right - px(ROOM));
            let to_right = right + px(plan.w) <= area.right;
            let x = if to_right { right - px(2.0) } else { left - px(plan.w - 2.0) };
            // (its first row beside the row it belongs to)
            let row_y = r.top + px(ROOM + row.y);
            let y = (row_y - px(PAD + IN)).min(area.bottom - px(view + 4.0)).max(area.top + px(4.0));
            let from = (if to_right { 0.0 } else { plan.w }, ((row_y - y) as f32 / self.scale + row.h * 0.5).min(view));
            if let Some(s) = Level::new(
                gfx,
                &self.comp,
                kids,
                plan,
                view,
                (x.max(area.left + px(4.0)), y),
                from,
                self.scale,
                self.still,
            ) {
                self.levels.push(s);
            }
        }
        if first && self.levels.len() > k + 1 {
            self.focus = k + 1;
            let l = &mut self.levels[k + 1];
            let to = plan::next(&l.items, None, 1);
            l.select(to);
        }
    }

    /// Closes the menus from `k` on (0: all of them).
    fn cut(&mut self, k: usize) {
        while self.levels.len() > k {
            let Some(mut l) = self.levels.pop() else { break };
            l.leave();
            self.leaving.push(l);
        }
        self.focus = self.focus.min(k.saturating_sub(1));
        self.waits = None;
    }

    /// Everything closes; `id`: what was chosen.
    fn end(&mut self, id: u32) {
        if self.done.is_some() {
            return;
        }
        let root = self.levels.first().map(|l| l.hwnd);
        self.done = Some(id);
        self.cut(0);
        unsafe {
            if let Some(h) = root {
                let _ = KillTimer(Some(h), T_WATCH);
                // (the keyboard goes back to the window it was taken from, unless another one has it by now)
                if GetForegroundWindow() == h && IsWindowVisible(self.back).as_bool() {
                    let _ = SetForegroundWindow(self.back);
                }
            }
        }
    }

    /// Row `i` of menu `k` was clicked, or entered with the keys.
    fn choose(&mut self, gfx: &Gfx, k: usize, i: usize, keys: bool) {
        let Some(it) = self.levels.get(k).and_then(|l| l.items.get(i)) else { return };
        if !it.kids.is_empty() {
            self.levels[k].select(Some(i));
            self.sub(gfx, k, i, keys);
            return;
        }
        let id = it.id;
        self.levels[k].select(Some(i));
        if self.still {
            self.end(id);
        } else {
            self.focus = k;
            self.chosen = Some((id, Instant::now()));
            self.levels[k].wake();
        }
    }

    /// The menu and the row at a point of the screen.
    fn at(&self, x: i32, y: i32) -> Option<(usize, Option<usize>)> {
        (0..self.levels.len()).rev().find_map(|k| {
            let l = &self.levels[k];
            let (px, py) = l.local(x, y, self.scale)?;
            Some((k, l.row_at(px, py)))
        })
    }

    /// The pointer is at (`x`, `y`): the row under it lights, and its sub-menu is due.
    fn point(&mut self, x: i32, y: i32) {
        let was = std::mem::replace(&mut self.ptr, (x, y));
        let Some((k, row)) = self.at(x, y) else {
            // off the menus: the last one's row goes out, those that hold a sub-menu open stay lit
            if let Some(l) = self.levels.last_mut() {
                l.select(None);
            }
            self.rest = None;
            return;
        };
        // a sub-menu is open beside this one: a pointer on its way to it crosses other rows
        if self.levels.len() > k + 1 && row != self.levels[k].sel {
            let to = self.levels[k + 1].edge(x, self.scale);
            let f = |p: (i32, i32)| (p.0 as f32, p.1 as f32);
            let on_way = to.is_some_and(|(c, d)| plan::heading(f(was), f((x, y)), c, d));
            let since = *self.waits.get_or_insert_with(Instant::now);
            if on_way && since.elapsed().as_secs_f32() < WAIT_FOR {
                return;
            }
        }
        self.waits = None;
        if row != self.levels[k].sel {
            self.cut(k + 1);
            self.levels[k].select(row);
        } else if self.levels.len() > k + 2 {
            self.cut(k + 2);
        } else if self.levels.len() == k + 2 {
            // (back on the row that opened the sub-menu: the sub-menu's own row goes out)
            self.levels[k + 1].select(None);
        }
        self.focus = k;
        self.rest = match (row, self.rest) {
            (Some(i), Some(r)) if (r.0, r.1) == (k, i) => Some(r),
            (Some(i), _) => Some((k, i, Instant::now())),
            _ => None,
        };
    }

    /// Every 50 ms while it is open.
    fn watch(&mut self, gfx: &Gfx) {
        if self.chosen.is_some() || self.done.is_some() {
            return;
        }
        let mut pt = POINT::default();
        let down = |k: u16| unsafe { GetAsyncKeyState(k as i32) as u16 & 0x8000 != 0 };
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let over = self.at(pt.x, pt.y).is_some();
        if !over && (down(VK_LBUTTON.0) || down(VK_RBUTTON.0)) {
            self.end(0);
            return;
        }
        if (pt.x, pt.y) != self.ptr || self.waits.is_some_and(|t| t.elapsed().as_secs_f32() >= WAIT_FOR) {
            self.point(pt.x, pt.y);
        }
        if let Some((k, i, t)) = self.rest {
            if t.elapsed().as_secs_f32() >= OPEN_AFTER {
                self.rest = None;
                if self.levels.len() == k + 1 && self.levels[k].sel == Some(i) {
                    self.sub(gfx, k, i, false);
                }
            }
        }
    }

    fn key(&mut self, gfx: &Gfx, vk: u16) {
        let k = self.focus.min(self.levels.len().saturating_sub(1));
        let Some(l) = self.levels.get(k) else { return };
        let (sel, n) = (l.sel, l.items.len());
        let go = |s: &mut Self, to: Option<usize>| {
            if to.is_some() {
                s.rest = None;
                s.cut(k + 1);
                s.focus = k;
                s.levels[k].select(to);
                s.levels[k].reveal();
            }
        };
        match vk {
            v if v == VK_DOWN.0 => go(self, plan::next(&self.levels[k].items, sel, 1)),
            v if v == VK_UP.0 => go(self, plan::next(&self.levels[k].items, sel, -1)),
            v if v == VK_HOME.0 => go(self, plan::next(&self.levels[k].items, None, 1)),
            v if v == VK_END.0 => go(self, plan::next(&self.levels[k].items, None, -1)),
            v if v == VK_ESCAPE.0 => self.end(0),
            v if v == VK_LEFT.0 && k > 0 => {
                self.cut(k);
                self.rest = None;
            }
            v if v == VK_RIGHT.0 => {
                if let Some(i) = sel.filter(|&i| i < n && !self.levels[k].items[i].kids.is_empty()) {
                    self.sub(gfx, k, i, true);
                }
            }
            v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
                if let Some(i) = sel {
                    self.choose(gfx, k, i, true);
                }
            }
            _ => {}
        }
    }

    /// A frame for the menu in window `h`. True when nothing is left of any menu.
    fn step(&mut self, gfx: &Gfx, h: HWND) -> bool {
        let (scale, still) = (self.scale, self.still);
        let mut blink = 1.0;
        if let Some((id, t)) = self.chosen {
            let t = t.elapsed().as_secs_f32();
            if self.levels.get(self.focus).is_some_and(|l| l.hwnd == h) {
                blink = if t < BLINK { 0.0 } else { 1.0 };
            }
            if t >= 2.0 * BLINK {
                self.chosen = None;
                self.end(id);
            }
        }
        let busy = self.chosen.is_some();
        if let Some(l) = self.levels.iter_mut().chain(self.leaving.iter_mut()).find(|l| l.hwnd == h) {
            l.step(gfx, scale, still, blink, busy);
        }
        self.leaving.retain(|l| l.show.value > 0.0);
        self.levels.is_empty() && self.leaving.is_empty()
    }
}

impl Level {
    #[allow(clippy::too_many_arguments)]
    fn new(
        gfx: &Gfx,
        comp: &Compositor,
        items: Vec<Item>,
        plan: plan::Plan,
        view: f32,
        at: (i32, i32),
        from: (f32, f32),
        scale: f32,
        still: bool,
    ) -> Option<Level> {
        let px = |v: f32| (v * scale).round() as i32;
        let (ww, wh) = (px(plan.w + 2.0 * ROOM), px(view + 2.0 * ROOM));
        let hwnd = create_window().ok()?;
        let (Ok(host), Ok(res)) = (Host::new_shared(hwnd, gfx, ww, wh, comp.clone()), Res::new(gfx)) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return None;
        };
        let mut show = Spring::unit(0.0, COME, 1.0);
        show.set_target(1.0);
        let mut l = Level {
            hwnd,
            host,
            res,
            items,
            plan,
            view,
            scroll: Scroll::new(),
            from,
            show,
            sel: None,
            last: 0,
            glow: Spring::unit(0.0, GLOW, 1.0),
            beat_at: None,
        };
        unsafe {
            let (x, y) = (at.0 - px(ROOM), at.1 - px(ROOM));
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, ww, wh, SWP_NOACTIVATE);
        }
        if still {
            l.show.snap(1.0);
        }
        l.draw(gfx, scale, 1.0);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        l.wake();
        Some(l)
    }

    fn wake(&mut self) {
        if self.beat_at.is_none() {
            self.beat_at = Some(Instant::now());
            crate::pacer::beat(self.hwnd);
        }
    }

    fn leave(&mut self) {
        self.show.set_params(GO, 1.0);
        self.show.set_target(0.0);
        self.wake();
    }

    fn most(&self) -> f32 {
        (self.plan.h - self.view).max(0.0)
    }

    /// Row `i` as it lies now (points from the menu's corner).
    fn row(&self, i: usize) -> Rect {
        self.plan.rows[i].translate(0.0, -self.scroll.at(self.view))
    }

    /// A point of the screen, from the menu's corner; None: outside it.
    fn local(&self, x: i32, y: i32, scale: f32) -> Option<(f32, f32)> {
        let mut r = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut r) }.ok()?;
        let (px, py) = ((x - r.left) as f32 / scale - ROOM, (y - r.top) as f32 / scale - ROOM);
        (px >= 0.0 && py >= 0.0 && px < self.plan.w && py < self.view).then_some((px, py))
    }

    /// The side of it that a pointer coming from `x` reaches first (screen pixels, its two ends).
    fn edge(&self, x: i32, scale: f32) -> Option<((f32, f32), (f32, f32))> {
        let mut r = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut r) }.ok()?;
        let room = ROOM * scale;
        let side = if x < (r.left + r.right) / 2 { r.left as f32 + room } else { r.right as f32 - room };
        // (its shadow's room counts: a little to spare above and below)
        Some(((side, r.top as f32), (side, r.bottom as f32)))
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.items.len()).find(|&i| !self.items[i].sep && self.row(i).contains(x, y))
    }

    fn select(&mut self, to: Option<usize>) {
        if to == self.sel {
            return;
        }
        self.sel = to;
        match to {
            // (from row to row the light is there at once, as in any menu; only leaving the rows it fades)
            Some(i) => {
                self.last = i;
                self.glow.snap(1.0);
            }
            None => self.glow.set_target(0.0),
        }
        self.wake();
    }

    /// The chosen row comes into view.
    fn reveal(&mut self) {
        let (Some(i), most) = (self.sel, self.most()) else { return };
        if most > 0.0 {
            let (r, at) = (self.plan.rows[i], self.scroll.to());
            let to = at.min(r.y - 2.0 * PAD).max(r.bottom() + 2.0 * PAD - self.view);
            self.scroll.go(to, most);
            self.wake();
        }
    }

    fn step(&mut self, gfx: &Gfx, scale: f32, still: bool, blink: f32, busy: bool) {
        let now = crate::pacer::now();
        let dt = self.beat_at.map_or(0.016, |t| now.duration_since(t).as_secs_f32()).clamp(0.0, 0.05);
        self.beat_at = Some(now);
        if still {
            self.show.finish();
            self.glow.finish();
        }
        let moving = self.show.step(dt) | self.glow.step(dt) | self.scroll.step(dt);
        self.draw(gfx, scale, blink);
        if !moving && !busy {
            self.beat_at = None;
            crate::pacer::rest(self.hwnd);
        }
    }

    fn draw(&mut self, gfx: &Gfx, sc: f32, blink: f32) {
        let k = self.show.value.clamp(0.0, 1.0);
        let grown = SMALL + (1.0 - SMALL) * k;
        let card = Rect::new(ROOM, ROOM, self.plan.w, self.view);
        // it unfolds out of the place it was asked for
        let (ox, oy) = (card.x + self.from.0, card.y + self.from.1);
        let now = Rect::new(ox + (card.x - ox) * grown, oy + (card.y - oy) * grown, card.w * grown, card.h * grown);
        let clear = crate::menubar::clear_glass();
        self.host.set_glass_styles(&[8]);
        self.host.set_glass_bend(crate::host::bend_level());
        self.host.set_glass(&[(Rect::new(now.x * sc, now.y * sc, now.w * sc, now.h * sc), RAD * grown * sc, k)]);
        let Ok((dc, _)) = self.host.begin_draw() else { return };
        {
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            p.smooth = true;
            p.clear();
            crate::gfx::set_ink(crate::glasscap::ink(self.hwnd.0 as isize));
            p.alpha = k;
            p.push_scale(grown, ox, oy);
            p.shadow(card, RAD, 0.22);
            glass(&p, card, clear, false);
            let off = self.scroll.at(self.view);
            let long = self.plan.h > self.view + 0.5;
            let cut = long && {
                let most = self.plan.h - self.view;
                let inside = Rect::new(card.x + 2.0, card.y + 3.0, card.w - 4.0, card.h - 6.0);
                p.push_fade_clip(inside, off.clamp(0.0, 22.0), (most - off).clamp(0.0, 22.0))
            };
            for g in &self.plan.groups {
                group(&p, g.translate(card.x, card.y - off));
            }
            let glow = self.glow.value.clamp(0.0, 1.0) * blink;
            for (i, it) in self.items.iter().enumerate() {
                let row = self.plan.rows[i].translate(card.x, card.y - off);
                if it.sep || row.bottom() < card.y || row.y > card.bottom() {
                    continue;
                }
                let on = i == self.last && glow > 0.0;
                if on {
                    lit(&p, row, glow, it.red);
                }
                let st = words_on(it.red, on && glow > 0.5);
                let sign = Rect::new(row.x + 6.0, row.y, 24.0, row.h);
                if it.check == Some(true) {
                    p.icon(Icon::Check, Rect::centered(sign.cx(), row.cy(), 13.0, 13.0), st.color);
                } else if let Some(ic) = it.icon {
                    p.icon(ic, Rect::centered(sign.cx(), row.cy(), 16.0, 16.0), st.color);
                }
                let end = if it.kids.is_empty() { 6.0 } else { 24.0 };
                p.text(&it.label, Rect::new(row.x + WORDS, row.y, row.w - WORDS - end, row.h), &st);
                if !it.kids.is_empty() {
                    let c = Color { a: st.color.a * 0.72, ..st.color };
                    p.glyph('\u{E76C}', Rect::new(row.right() - 24.0, row.y, 18.0, row.h), 10.5, c);
                }
            }
            if cut {
                p.pop_round_clip();
            }
        }
        let _ = self.host.end_draw();
        self.res.end_frame();
    }
}

impl Drop for Level {
    fn drop(&mut self) {
        crate::pacer::rest(self.hwnd);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_WATCH);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// A message for one of the menus' windows (None: Windows' own answer).
fn message(gfx: &Gfx, h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let done = Some(LRESULT(0));
    let mut empty = false;
    let answer = POP.with(|p| {
        let mut p = p.try_borrow_mut().ok()?;
        let m = p.as_mut()?;
        let open = m.done.is_none() && m.chosen.is_none();
        let here = || {
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(h, &mut pt);
            }
            (pt.x, pt.y)
        };
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            // (a click on a sub-menu must not take the keys from the first menu)
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_APP_FRAME => {
                empty = m.step(gfx, h);
                crate::pacer::drawn(h);
                done
            }
            WM_TIMER if wp.0 == T_WATCH => {
                m.watch(gfx);
                done
            }
            crate::glasscap::WM_INK => {
                let sc = m.scale;
                if let Some(l) = m.levels.iter_mut().chain(m.leaving.iter_mut()).find(|l| l.hwnd == h) {
                    l.draw(gfx, sc, 1.0);
                }
                done
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => {
                if open {
                    m.end(0);
                }
                None
            }
            _ if !open => None,
            WM_MOUSEMOVE => {
                let (x, y) = here();
                // (only a pointer that really moved: one lying still must not take the choice from the keys)
                if (x, y) != m.ptr {
                    m.point(x, y);
                }
                done
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                let k = m.at(pt.x, pt.y).map_or(m.levels.len().saturating_sub(1), |a| a.0);
                let d = -(((wp.0 >> 16) & 0xFFFF) as i16 as f32);
                if let Some(l) = m.levels.get_mut(k) {
                    let most = l.most();
                    if most > 0.0 {
                        l.scroll.turn(d / 120.0 * 84.0, d.abs() < 100.0, most);
                        l.wake();
                    }
                }
                done
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let (x, y) = here();
                if let Some((k, Some(i))) = m.at(x, y) {
                    m.choose(gfx, k, i, false);
                }
                done
            }
            WM_KEYDOWN => {
                m.key(gfx, wp.0 as u16);
                done
            }
            WM_CHAR => {
                let k = m.focus.min(m.levels.len().saturating_sub(1));
                let c = char::from_u32(wp.0 as u32).filter(|c| c.is_alphanumeric());
                if let (Some(c), Some(l)) = (c, m.levels.get_mut(k)) {
                    if let Some(i) = plan::letter(&l.items, l.sel, c) {
                        l.select(Some(i));
                        l.reveal();
                        m.rest = None;
                        m.cut(k + 1);
                    }
                }
                done
            }
            _ => None,
        }
    });
    if empty {
        clear();
    }
    answer
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(|| with_app(|a| message(a.pop_kit().0, hwnd, msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The free part of the screen with the point on it, and how large that screen shows things.
fn screen_at(pt: POINT) -> (RECT, f32) {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let dpi = dx.max(48) as f32 / 96.0;
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            return (mi.rcMonitor, dpi);
        }
        (RECT { left: pt.x - 640, top: pt.y - 480, right: pt.x + 640, bottom: pt.y + 480 }, dpi)
    }
}

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Notch Menu"),
            WS_POPUP,
            0,
            0,
            8,
            8,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        let no_round = DWMWCP_DONOTROUND;
        let size = std::mem::size_of_val(&no_round) as u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as _, size);
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        Ok(hwnd)
    }
}
