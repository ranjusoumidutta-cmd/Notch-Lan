//! p605: how an alert is laid out and worded: plain sums and text rules, with nothing of Windows in them.

use crate::util::Rect;

/// The widths a card can have (dips): the narrowest one its words and button names sit well in.
pub const WIDTHS: [f32; 4] = [260.0, 320.0, 380.0, 440.0];
/// The buttons' distance from the card's edge, and their height. The card's corner is the button's own corner plus that
/// distance, so the two curves run side by side.
/// p631: macOS 27's own, measured on its dialogs: every button is 28 tall, one over the other 6 apart, two side by side 8.
pub const EDGE: f32 = 16.0;
pub const BTN_H: f32 = 28.0;
pub const BTN_GAP: f32 = 8.0;
const STACK_H: f32 = BTN_H;
const STACK_GAP: f32 = 6.0;
pub const CARD_R: f32 = 27.0;
/// The words' and the picture's distance from the card's edge.
pub const TEXT_IN: f32 = 22.0;
pub const TOP: f32 = 20.0;
pub const ICON: f32 = 56.0;
/// Between the picture and the words, the head and the title, the title and the message, the words and the buttons.
const ICON_GAP: f32 = 12.0;
const HEAD_GAP: f32 = 2.0;
const BODY_GAP: f32 = 10.0;
const BTN_TOP: f32 = 16.0;
/// The room a button keeps on each side of its name.
const NAME_IN: f32 = 14.0;

/// Where everything of an alert is (dips, from the card's own top left corner).
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub w: f32,
    pub h: f32,
    pub icon: Rect,
    /// the window the words are seen through, and how tall they are in all (more than the window: they scroll)
    pub view: Rect,
    pub text_h: f32,
    /// the words themselves (from the top of the words)
    pub head: Rect,
    pub title: Rect,
    pub body: Rect,
    pub btns: Vec<Rect>,
    /// a button's name takes more than one line
    pub wrap: bool,
}

/// What a plan is made from: how tall each piece of text is at a width, and how wide each button's name is.
pub struct Sizes<'a> {
    pub icon: bool,
    /// (head, title, message) at a width; 0 for one that is not there
    pub text: &'a mut dyn FnMut(f32) -> [f32; 3],
    pub names: &'a [f32],
    /// how tall name `i` is, wrapped at a width
    pub name_h: &'a mut dyn FnMut(usize, f32) -> f32,
    /// the tallest the card may be (the screen's room)
    pub max_h: f32,
    /// the box reads from right to left
    pub rtl: bool,
}

pub fn plan(s: Sizes) -> Plan {
    let n = s.names.len();
    let widest = s.names.iter().fold(0.0f32, |a, b| a.max(*b));
    let icon_h = if s.icon { ICON + ICON_GAP } else { 0.0 };
    let words = |t: &[f32; 3]| {
        let mut h = t[0] + t[1];
        if t[0] > 0.0 && t[1] > 0.0 {
            h += HEAD_GAP;
        }
        if t[2] > 0.0 {
            h += t[2] + if h > 0.0 { BODY_GAP } else { 0.0 };
        }
        h
    };
    // the narrowest card its words are no taller than wide in, and its button names fit
    let last = WIDTHS[WIDTHS.len() - 1];
    let mut w = last;
    let mut t = [0.0; 3];
    for c in WIDTHS {
        t = (s.text)(c - 2.0 * TEXT_IN);
        if c == last || (words(&t) <= c * 0.85 && widest + 2.0 * NAME_IN <= c - 2.0 * EDGE) {
            w = c;
            break;
        }
    }
    let text_h = words(&t);
    // side by side when there are two and both names fit; else one over the other
    let inner = w - 2.0 * EDGE;
    let half = (inner - BTN_GAP) * 0.5;
    let row = n == 1 || (n == 2 && widest + 2.0 * NAME_IN <= half);
    let bw = if row && n == 2 { half } else { inner };
    let (one_h, gap) = if row { (BTN_H, BTN_GAP) } else { (STACK_H, STACK_GAP) };
    let mut wrap = false;
    let heights: Vec<f32> = (0..n)
        .map(|i| {
            if s.names[i] + 2.0 * NAME_IN <= bw + 0.5 {
                return one_h;
            }
            wrap = true;
            ((s.name_h)(i, bw - 2.0 * NAME_IN) + 14.0).max(one_h).ceil()
        })
        .collect();
    let btn_h = if row {
        heights.iter().fold(0.0f32, |a, b| a.max(*b))
    } else {
        heights.iter().sum::<f32>() + gap * (n.max(1) - 1) as f32
    };
    let around = TOP + icon_h + BTN_TOP + btn_h + EDGE;
    let view_h = text_h.min((s.max_h - around).max(48.0));
    let h = (around + view_h).ceil();
    let iw = w - 2.0 * TEXT_IN;
    let ix = if s.rtl { w - TEXT_IN - ICON } else { TEXT_IN };
    let title_y = if t[0] > 0.0 { t[0] + HEAD_GAP } else { 0.0 };
    let body_y = title_y + t[1] + if t[1] > 0.0 || t[0] > 0.0 { BODY_GAP } else { 0.0 };
    let by = h - EDGE - btn_h;
    let mut y = by;
    let btns = (0..n)
        .map(|i| {
            if row {
                // (the order given runs from the leading side to the trailing side)
                let at = if s.rtl { n - 1 - i } else { i };
                Rect::new(EDGE + at as f32 * (bw + BTN_GAP), by, bw, btn_h)
            } else {
                let r = Rect::new(EDGE, y, bw, heights[i]);
                y += heights[i] + gap;
                r
            }
        })
        .collect();
    Plan {
        w,
        h,
        icon: Rect::new(ix, TOP, ICON, ICON),
        view: Rect::new(TEXT_IN, TOP + icon_h, iw, view_h),
        text_h,
        head: Rect::new(0.0, 0.0, iw, t[0]),
        title: Rect::new(0.0, title_y, iw, t[1]),
        body: Rect::new(0.0, body_y, iw, t[2]),
        btns,
        wrap,
    }
}

/// Which way the buttons go, first to last (leading to trailing in a row, top to bottom in a stack), from each one's
/// number in the Windows box and which one Return presses. The one Return presses is on the trailing side of a row and at
/// the top of a stack; the one that calls it off is on the leading side and at the bottom, even when Return presses it.
pub fn order(ids: &[i32], main: Option<usize>) -> Vec<usize> {
    let n = ids.len();
    // the one that calls it off: Cancel, else No, else Abort (unless Return presses Abort)
    let off = [2, 7, 3]
        .iter()
        .find_map(|id| ids.iter().position(|x| x == id).filter(|&i| *id != 3 || main != Some(i)))
        .filter(|_| n > 1);
    let mut v: Vec<usize> = (0..n).collect();
    let rank = |i: &usize| match *i {
        i if Some(i) == off => 2,
        i if Some(i) == main => 0,
        _ => 1,
    };
    v.sort_by_key(rank);
    if n == 2 {
        v.reverse();
    }
    v
}

/// Whether a button's name says that something will be lost.
pub fn danger(name: &str) -> bool {
    let n = name.trim().to_lowercase().replace('\u{2019}', "'");
    const FIRST: [&str; 36] = [
        "delete",
        "erase",
        "discard",
        "remove",
        "replace",
        "overwrite",
        "uninstall",
        "format",
        "reset",
        "don't save",
        "do not save",
        "löschen",
        "entfernen",
        "verwerfen",
        "ersetzen",
        "überschreiben",
        "nicht speichern",
        "supprimer",
        "effacer",
        "remplacer",
        "ne pas enregistrer",
        "eliminar",
        "borrar",
        "descartar",
        "reemplazar",
        "no guardar",
        "elimina",
        "sostituisci",
        "non salvare",
        "excluir",
        "apagar",
        "substituir",
        "não salvar",
        "verwijderen",
        "vervangen",
        "niet opslaan",
    ];
    FIRST.iter().any(|w| n.strip_prefix(w).is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric())))
}

/// A message as its title (what happened, bold) and the rest under it. Nothing of it is left out.
pub fn split(msg: &str) -> (String, String) {
    let msg = msg.replace("\r\n", "\n").replace('\r', "\n");
    let msg = msg.trim();
    let two = |a: &str, b: &str| (a.trim().to_string(), b.trim().to_string());
    if let Some((a, b)) = msg.split_once("\n\n") {
        return two(a, b);
    }
    // a line that ends a sentence, or is followed by one that starts something new
    if let Some((a, b)) = msg.split_once('\n') {
        let ends = a.trim_end().ends_with(['.', '?', '!', ':', '\u{3002}', '\u{FF1F}', '\u{FF01}', '\u{FF1A}']);
        if ends || !b.trim_start().starts_with(|c: char| c.is_lowercase()) {
            return two(a, b);
        }
    }
    // a long message in one piece: its first sentence is the title
    if msg.chars().map(|c| if c as u32 >= 0x2E80 { 2 } else { 1 }).sum::<usize>() > 80 {
        let cs: Vec<(usize, char)> = msg.char_indices().collect();
        for k in 0..cs.len() {
            if k > 140 {
                break;
            }
            let c = cs[k].1;
            let wide = matches!(c, '\u{3002}' | '\u{FF1F}' | '\u{FF01}');
            if !wide && !matches!(c, '.' | '?' | '!') {
                continue;
            }
            let end = cs[k].0 + c.len_utf8();
            let rest = &msg[end..];
            if rest.trim().is_empty() {
                break;
            }
            // (not inside a name or a number, nor after a short word such as "Mr." or "e.g.")
            let next = rest.trim_start().chars().next().unwrap_or(' ');
            let word = msg[..cs[k].0].chars().rev().take_while(|c| c.is_alphanumeric()).count();
            let starts = rest.starts_with(char::is_whitespace) && !next.is_lowercase() && !next.is_numeric();
            if wide || (starts && k >= 12 && (word == 0 || word >= 3 || c != '.')) {
                return two(&msg[..end], rest);
            }
        }
    }
    (msg.to_string(), String::new())
}

/// The alert's words from the box's caption and its message: (the small line over the title, the title, the message).
/// The caption is kept, unless it only names the app (its picture does that) or is said again in the words.
pub fn words(caption: &str, title: String, body: String, app: &str) -> (String, String, String) {
    let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let cap = caption.trim();
    let k = key(cap);
    let none = String::new;
    if title.is_empty() {
        return (none(), cap.to_string(), body);
    }
    if k.is_empty() || k == key(app) || key(&title).contains(&k) || key(&body).contains(&k) {
        return (none(), title, body);
    }
    let whole = |t: String, b: String| if b.is_empty() { t } else { t + "\n\n" + &b };
    // the question is in the caption, or the message has no short start of its own: the caption is the title
    if cap.ends_with(['?', '\u{FF1F}']) && !title.ends_with(['?', '\u{FF1F}']) || title.chars().count() > 160 {
        return (none(), cap.to_string(), whole(title, body));
    }
    (cap.to_string(), title, body)
}
