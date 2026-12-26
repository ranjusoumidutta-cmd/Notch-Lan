//! What Siri may only do after a yes (a command, deleting files, restarting the PC): the requests that wait for it.
//!
//! Each request has a number of its own and belongs to one question (its stop flag is what tells it apart), so the
//! launcher and the Siri window each show and answer only their own. The words on the card are made from the very text
//! that is then run, and that text is only handed out with the yes. Whatever is not clearly a yes is a no.
//!
//! (Nothing here knows about windows or drawing, so it can be tried by itself.)

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a request waits for its answer.
pub const WAIT: Duration = Duration::from_secs(120);
/// How long all of a card shows before a click on it counts (one already on its way as it comes up says nothing).
pub const GUARD: Duration = Duration::from_millis(500);

/// One request as its card shows it.
pub struct Card {
    pub id: u64,
    /// "Siri wants to delete 2 files".
    pub title: String,
    /// All of what it does, with the text that will run as it is (see `visible`).
    pub text: String,
}

struct Req {
    card: Arc<Card>,
    /// The question it belongs to (set: that question was stopped).
    of: Arc<AtomicBool>,
    /// What runs after a yes: the text the card was made from.
    runs: Vec<String>,
    answer: Option<bool>,
}

/// The requests that wait, the oldest first.
pub struct Desk {
    next: AtomicU64,
    list: Mutex<Vec<Req>>,
}

impl Desk {
    pub const fn new() -> Desk {
        Desk { next: AtomicU64::new(1), list: Mutex::new(Vec::new()) }
    }

    /// Asks for `runs`, for the question `of`, and waits. After a yes they are given back, to be run just as they are;
    /// everything else (a no, the question stopped or its window closed, `wait` over, a broken lock) is None.
    /// `say` is what the app itself says about it; with `lines` a text may have lines of its own (a command).
    pub fn ask(
        &self,
        of: &Arc<AtomicBool>,
        title: String,
        say: &str,
        runs: Vec<String>,
        lines: bool,
        wait: Duration,
    ) -> Option<Vec<String>> {
        if of.load(Ordering::SeqCst) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut text = say.to_string();
        for r in &runs {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&visible(r, lines));
        }
        let card = Arc::new(Card { id, title, text });
        // (whichever way this ends, its own request goes with it, and only its own)
        let _own = Own(self, id);
        match self.list.lock() {
            Ok(mut l) => l.push(Req { card, of: of.clone(), runs, answer: None }),
            Err(e) => {
                // (a lock that broke: all that waited is a no, and the next request can be asked again)
                e.into_inner().clear();
                self.list.clear_poison();
                return None;
            }
        }
        let t0 = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(80).min(wait / 4));
            let mut l = self.list.lock().ok()?;
            let at = l.iter().position(|r| r.card.id == id)?;
            // (stopped just as the yes was given: a no)
            if of.load(Ordering::SeqCst) {
                return None;
            }
            match l[at].answer {
                Some(true) => return Some(l.remove(at).runs),
                Some(false) => return None,
                None if t0.elapsed() >= wait => return None,
                None => {}
            }
        }
    }

    /// The request of this question that waits for an answer.
    pub fn pending(&self, of: &Arc<AtomicBool>) -> Option<Arc<Card>> {
        if of.load(Ordering::SeqCst) {
            return None;
        }
        let l = self.list.lock().ok()?;
        l.iter().find(|r| r.answer.is_none() && Arc::ptr_eq(&r.of, of)).map(|r| r.card.clone())
    }

    /// The user's answer to request `id` of this question. True when it was still waiting for one.
    pub fn answer(&self, of: &Arc<AtomicBool>, id: u64, yes: bool) -> bool {
        let Ok(mut l) = self.list.lock() else { return false };
        match l.iter_mut().find(|r| r.card.id == id && Arc::ptr_eq(&r.of, of)) {
            Some(r) if r.answer.is_none() => {
                r.answer = Some(yes);
                true
            }
            _ => false,
        }
    }

    /// The question is stopped, or its window goes: all it asked is a no (also a yes that was not taken yet).
    pub fn deny(&self, of: &Arc<AtomicBool>) {
        if let Ok(mut l) = self.list.lock() {
            l.iter_mut().filter(|r| Arc::ptr_eq(&r.of, of)).for_each(|r| r.answer = Some(false));
        }
    }
}

/// Takes a request off the desk when its wait ends.
struct Own<'a>(&'a Desk, u64);

impl Drop for Own<'_> {
    fn drop(&mut self) {
        let mut l = match self.0.list.lock() {
            Ok(l) => l,
            Err(e) => e.into_inner(),
        };
        l.retain(|r| r.card.id != self.1);
    }
}

/// Which click on a card counts: one that goes down and is let go on the same button of the same request, after all of
/// that request has shown for a moment.
#[derive(Default)]
pub struct Gate {
    id: u64,
    since: Option<Instant>,
    press: Option<bool>,
}

impl Gate {
    /// The card of request `id` (0: none) is drawn, `full`: all of it shows. True when it is another request than before:
    /// everything starts over.
    pub fn show(&mut self, id: u64, full: bool, now: Instant) -> bool {
        let new = id != self.id;
        if new {
            *self = Gate { id, since: None, press: None };
        }
        if full && id != 0 && self.since.is_none() {
            self.since = Some(now);
        }
        new
    }

    /// The mouse went down on Allow (true), Don't Allow (false) or neither.
    pub fn down(&mut self, on: Option<bool>, now: Instant) {
        let ripe = self.since.is_some_and(|t| now.saturating_duration_since(t) >= GUARD);
        self.press = on.filter(|_| ripe);
    }

    /// Is the mouse down on one of the buttons?
    pub fn held(&self) -> bool {
        self.press.is_some()
    }

    /// The mouse was let go: the answer that was clicked, and the request it is for.
    pub fn up(&mut self, on: Option<bool>) -> Option<(u64, bool)> {
        let p = self.press.take()?;
        (on == Some(p) && self.id != 0).then_some((self.id, p))
    }
}

/// A text as it is, with what cannot be seen in it, or turns the writing direction round, written out ("⟨U+202E⟩").
/// Without `lines` a line break is written out too (in a name it would look like a second one).
pub fn visible(s: &str, lines: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' if lines => out.push('\n'),
            '\r' if lines && it.peek() == Some(&'\n') => {}
            // (PowerShell starts a new line at a lone one too)
            '\r' if lines => out.push_str("\u{27E8}U+000D\u{27E9}\n"),
            '\t' if lines => out.push(c),
            _ if unseen(c) => out.push_str(&format!("\u{27E8}U+{:04X}\u{27E9}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

/// Is this a character that shows as nothing or as a plain space, or changes the direction of the writing?
fn unseen(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(c as u32,
            0xAD | 0x34F | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890 | 0x891 | 0x8E2 | 0x115F | 0x1160
            | 0x17B4 | 0x17B5 | 0x180B..=0x180F | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0x2800
            | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFFC | 0x110BD | 0x110CD | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3 | 0x1D159 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF | 0xE000..=0xF8FF
            | 0xF0000..=0x10FFFF)
}
