//! The Siri window's text, without any drawing: what is typed (a caret, a selection, undo), and an answer's markdown
//! taken apart into the blocks it is shown as.

/// A box of text being typed: the text, the caret, the other end of the selection, and what can be undone.
/// (Places are byte places in the text, always between whole letters.)
#[derive(Default)]
pub struct Edit {
    pub text: String,
    pub at: usize,
    pub from: usize,
    /// Several lines (a line break can be typed or pasted), and the most letters it takes.
    pub many: bool,
    pub most: usize,
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
    /// Typing in a row is undone together.
    run: bool,
    /// The first half of a letter Windows sends in two (an emoji).
    half: Option<u16>,
}

impl Edit {
    pub fn new(many: bool, most: usize) -> Self {
        Self { many, most, ..Default::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The selection, first end first.
    pub fn sel(&self) -> (usize, usize) {
        (self.at.min(self.from), self.at.max(self.from))
    }

    pub fn selected(&self) -> &str {
        let (a, b) = self.sel();
        &self.text[a..b]
    }

    /// Other text altogether (nothing to undo).
    pub fn set(&mut self, s: &str) {
        self.text = s.to_string();
        self.at = s.len();
        self.from = self.at;
        self.undo.clear();
        self.redo.clear();
        self.run = false;
    }

    fn keep(&mut self, typing: bool) {
        if !(typing && self.run) {
            self.undo.push((self.text.clone(), self.at, self.from));
            if self.undo.len() > 100 {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.run = typing;
    }

    /// `s` takes the selection's place (cut to the room there is).
    pub fn insert(&mut self, s: &str) {
        let (a, b) = self.sel();
        let room = self.most.saturating_sub(self.text.chars().count() - self.text[a..b].chars().count());
        let s: String = s
            .replace("\r\n", "\n")
            .chars()
            .map(|c| match c {
                '\r' | '\n' if !self.many => ' ',
                '\r' => '\n',
                '\t' => ' ',
                c => c,
            })
            .filter(|c| !c.is_control() || *c == '\n')
            .take(room)
            .collect();
        if s.is_empty() && a == b {
            return;
        }
        // (one letter after another is undone together, a word at a time)
        let one = a == b && s.chars().count() == 1 && !s.ends_with(char::is_whitespace);
        self.keep(one);
        self.text.replace_range(a..b, &s);
        self.at = a + s.len();
        self.from = self.at;
    }

    /// A letter as Windows sends it (an emoji comes in two halves). True once something was typed.
    pub fn unit(&mut self, u: u16) -> bool {
        let c = match (self.half.take(), u) {
            (_, 0xD800..=0xDBFF) => {
                self.half = Some(u);
                return false;
            }
            (Some(h), 0xDC00..=0xDFFF) => char::decode_utf16([h, u]).next().and_then(|r| r.ok()),
            _ => char::from_u32(u as u32),
        };
        match c.filter(|c| !c.is_control()) {
            Some(c) => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                true
            }
            None => false,
        }
    }

    /// The caret at `to` (`keep`: the selection reaches there).
    pub fn go(&mut self, to: usize, keep: bool) {
        self.at = to.min(self.text.len());
        if !keep {
            self.from = self.at;
        }
        self.run = false;
    }

    pub fn select_all(&mut self) {
        self.from = 0;
        self.at = self.text.len();
        self.run = false;
    }

    /// The word at `i`.
    pub fn select_word(&mut self, i: usize) {
        let (a, b) = word_at(&self.text, i);
        self.from = a;
        self.at = b;
        self.run = false;
    }

    pub fn left(&mut self, word: bool, keep: bool) {
        let (a, b) = self.sel();
        let to = if a != b && !keep { a } else { before(&self.text, self.at, word) };
        self.go(to, keep);
    }

    pub fn right(&mut self, word: bool, keep: bool) {
        let (a, b) = self.sel();
        let to = if a != b && !keep { b } else { after(&self.text, self.at, word) };
        self.go(to, keep);
    }

    /// Takes the selection away, or the letter (or word) before or after the caret. False when there was nothing.
    pub fn erase(&mut self, forward: bool, word: bool) -> bool {
        let (a, b) = self.sel();
        if a == b {
            let to = if forward { after(&self.text, self.at, word) } else { before(&self.text, self.at, word) };
            if to == self.at {
                return false;
            }
            self.from = to;
        }
        self.insert("");
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(u) = self.undo.pop() else { return false };
        self.redo.push((std::mem::replace(&mut self.text, u.0), self.at, self.from));
        (self.at, self.from, self.run) = (u.1, u.2, false);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(u) = self.redo.pop() else { return false };
        self.undo.push((std::mem::replace(&mut self.text, u.0), self.at, self.from));
        (self.at, self.from, self.run) = (u.1, u.2, false);
        true
    }
}

/// A place counted as DirectWrite counts (UTF-16), and back.
pub fn to16(s: &str, i: usize) -> u32 {
    s[..i.min(s.len())].encode_utf16().count() as u32
}

pub fn from16(s: &str, i: u32) -> usize {
    let mut n = 0u32;
    for (b, c) in s.char_indices() {
        if n >= i {
            return b;
        }
        n += c.len_utf16() as u32;
    }
    s.len()
}

/// A sign that belongs to the letter before it (an accent, an emoji's skin colour or joiner).
fn joins(c: char) -> bool {
    matches!(c as u32, 0x300..=0x36F | 0x200D | 0x20E3 | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
}

fn before(s: &str, i: usize, word: bool) -> usize {
    let mut it = s[..i].char_indices().rev().peekable();
    if word {
        let mut to = i;
        while let Some((b, c)) = it.peek().copied() {
            if c.is_alphanumeric() {
                break;
            }
            to = b;
            it.next();
        }
        while let Some((b, c)) = it.peek().copied() {
            if !c.is_alphanumeric() && !joins(c) && c != '\'' {
                break;
            }
            to = b;
            it.next();
        }
        return to;
    }
    while let Some((b, c)) = it.next() {
        let joined = it.peek().is_some_and(|(_, p)| *p == '\u{200D}');
        if !joins(c) && !joined {
            return b;
        }
    }
    0
}

fn after(s: &str, i: usize, word: bool) -> usize {
    let mut it = s[i..].char_indices().map(|(b, c)| (i + b, c)).peekable();
    if word {
        while it.peek().is_some_and(|(_, c)| !c.is_alphanumeric()) {
            it.next();
        }
        while it.peek().is_some_and(|(_, c)| c.is_alphanumeric() || joins(*c) || *c == '\'') {
            it.next();
        }
        return it.peek().map_or(s.len(), |(b, _)| *b);
    }
    let mut last = match it.next() {
        Some((_, c)) => c,
        None => return s.len(),
    };
    while let Some((b, c)) = it.peek().copied() {
        if !joins(c) && last != '\u{200D}' {
            return b;
        }
        last = c;
        it.next();
    }
    s.len()
}

/// The word (or the run of spaces or signs) round `i`.
pub fn word_at(s: &str, i: usize) -> (usize, usize) {
    let kind =
        |c: char| if c.is_alphanumeric() || c == '_' || c == '\'' || joins(c) { 2 } else { c.is_whitespace() as u8 };
    let Some(c) = s[i.min(s.len())..].chars().next().or_else(|| s.chars().next_back()) else { return (0, 0) };
    let k = kind(c);
    let i = if i >= s.len() { s.len() - c.len_utf8() } else { i };
    let a = s[..i].char_indices().rev().take_while(|(_, c)| kind(*c) == k).last().map_or(i, |(b, _)| b);
    let b = s[i..].char_indices().take_while(|(_, c)| kind(*c) == k).last().map_or(i, |(b, c)| i + b + c.len_utf8());
    (a, b)
}

// -- an answer's blocks -------------------------------------------------------------------------------------

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const CODE: u8 = 4;

/// Words with their look: which part (UTF-16 places) is bold, slanted or code.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Rich {
    pub text: String,
    pub spans: Vec<(u32, u32, u8)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text(Rich),
    /// A heading (1 is the biggest).
    Head(u8, Rich),
    /// One point of a list: how deep it is, its bullet or number, its words.
    Item(u8, String, Rich),
    Quote(Rich),
    Code(String),
    /// Rows of cells, the first the headings.
    Table(Vec<Vec<Rich>>),
    Rule,
}

/// An answer taken apart into its blocks (the picture lines are left out: they are shown as pictures).
pub fn blocks(answer: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let lines: Vec<&str> = answer
        .lines()
        .filter(|l| {
            let t = l.trim_start().to_ascii_lowercase();
            !(t.starts_with("[[image") || t.starts_with("[image:"))
        })
        .collect();
    let mut i = 0;
    // (the block the next line of plain words goes on with)
    let mut open = false;
    while i < lines.len() {
        let (l, t) = (lines[i], lines[i].trim());
        let deep = l.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
        i += 1;
        if t.is_empty() {
            open = false;
            continue;
        }
        if let Some(f) = ["```", "~~~"].into_iter().find(|f| t.starts_with(*f)) {
            // (code on one line between the fences is plain code)
            if t.len() > 6 && t.ends_with(f) {
                out.push(Block::Code(t[3..t.len() - 3].trim().to_string()));
                open = false;
                continue;
            }
            let mut code: Vec<&str> = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with(f) {
                code.push(lines[i].trim_end());
                i += 1;
            }
            i += 1;
            // (inside a list the code is set in as the list is: that much comes off)
            let cut = deep.min(
                code.iter()
                    .filter(|c| !c.trim().is_empty())
                    .map(|c| c.len() - c.trim_start_matches(' ').len())
                    .min()
                    .unwrap_or(0),
            );
            let code = code.iter().map(|c| c.get(cut..).unwrap_or("")).collect::<Vec<_>>().join("\n");
            if !code.trim().is_empty() {
                out.push(Block::Code(code.replace('\t', "    ").trim_end().to_string()));
            }
            open = false;
            continue;
        }
        if t.contains('|') && lines.get(i).is_some_and(|n| is_ruler(n)) {
            let mut rows = vec![cells(t)];
            i += 1;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                rows.push(cells(lines[i].trim()));
                i += 1;
            }
            let n = rows[0].len().max(1);
            for r in rows.iter_mut() {
                r.resize(n, Rich::default());
            }
            out.push(Block::Table(rows));
            open = false;
            continue;
        }
        let bare: String = t.chars().filter(|c| !c.is_whitespace()).collect();
        if bare.len() >= 3 && ["-", "*", "_"].iter().any(|c| bare.chars().all(|x| x.to_string() == **c)) {
            out.push(Block::Rule);
            open = false;
            continue;
        }
        let hashes = t.len() - t.trim_start_matches('#').len();
        if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
            out.push(Block::Head(hashes as u8, rich(t[hashes..].trim().trim_end_matches('#').trim_end())));
            open = false;
            continue;
        }
        if let Some(q) = t.strip_prefix('>') {
            match out.last_mut() {
                Some(Block::Quote(r)) if open => join(r, rich(q.trim())),
                _ => out.push(Block::Quote(rich(q.trim()))),
            }
            open = true;
            continue;
        }
        if let Some((mark, rest)) = bullet(t) {
            out.push(Block::Item((deep / 2).min(3) as u8, mark, rich(rest)));
            open = true;
            continue;
        }
        match out.last_mut() {
            Some(Block::Text(r)) if open => join(r, rich(t)),
            Some(Block::Item(_, _, r)) if open && deep >= 2 => join(r, rich(t)),
            _ => out.push(Block::Text(rich(t))),
        }
        open = true;
    }
    out
}

fn join(a: &mut Rich, b: Rich) {
    a.text.push('\n');
    let n = a.text.encode_utf16().count() as u32;
    a.text.push_str(&b.text);
    a.spans.extend(b.spans.into_iter().map(|(s, l, w)| (s + n, l, w)));
}

/// "- words", "* words", "1. words": the mark as it is shown, and the words.
fn bullet(t: &str) -> Option<(String, &str)> {
    for b in ["- ", "* ", "+ ", "\u{2022} "] {
        if let Some(r) = t.strip_prefix(b) {
            return Some(("\u{2022}".into(), r.trim_start()));
        }
    }
    let n = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    let rest = t.get(n..)?;
    if (1..=3).contains(&n) && (rest.starts_with(". ") || rest.starts_with(") ")) {
        return Some((format!("{}.", &t[..n]), rest[2..].trim_start()));
    }
    None
}

/// The line of dashes under a table's headings.
fn is_ruler(l: &str) -> bool {
    let t = l.trim();
    t.contains('-') && t.contains('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn cells(l: &str) -> Vec<Rich> {
    let l = l.strip_prefix('|').unwrap_or(l);
    let l = l.strip_suffix('|').unwrap_or(l);
    let (mut out, mut cur, mut code, mut esc) = (Vec::new(), String::new(), false, false);
    for c in l.chars() {
        match c {
            '|' if esc => {
                cur.pop();
                cur.push('|');
            }
            '|' if !code => out.push(rich(std::mem::take(&mut cur).trim())),
            c => {
                code ^= c == '`';
                cur.push(c);
            }
        }
        esc = c == '\\' && !esc;
    }
    out.push(rich(cur.trim()));
    out
}

/// A line's words, the marks round them taken off and kept as looks.
fn rich(s: &str) -> Rich {
    let ch: Vec<char> = s.chars().collect();
    let mut out = Rich::default();
    run(&ch, 0, &mut out);
    out
}

fn run(ch: &[char], look: u8, out: &mut Rich) {
    let put = |out: &mut Rich, s: &str, look: u8| {
        if s.is_empty() {
            return;
        }
        if look != 0 {
            let n = out.text.encode_utf16().count() as u32;
            out.spans.push((n, s.encode_utf16().count() as u32, look));
        }
        out.text.push_str(s);
    };
    let mut plain = String::new();
    let mut i = 0;
    let find = |from: usize, m: &[char]| (from..ch.len().saturating_sub(m.len() - 1)).find(|&k| ch[k..].starts_with(m));
    while i < ch.len() {
        let c = ch[i];
        let next = ch.get(i + 1).copied();
        // (a backslash before a mark takes the mark as it is; in the path of a file it is only a backslash)
        let path = i > 0 && (ch[i - 1].is_alphanumeric() || matches!(ch[i - 1], ':' | '\\' | '%' | '.'));
        if c == '\\' && !path && next.is_some_and(|n| n.is_ascii_punctuation() && !matches!(n, '\\' | '"' | '%')) {
            plain.push(next.unwrap());
            i += 2;
            continue;
        }
        if c == '`' {
            if let Some(e) = find(i + 1, &['`']).filter(|&e| e > i + 1) {
                put(out, &std::mem::take(&mut plain), look);
                put(out, &ch[i + 1..e].iter().collect::<String>(), look | CODE);
                i = e + 1;
                continue;
            }
        }
        if c == '*' || c == '_' {
            let n = ch[i..].iter().take(3).take_while(|x| **x == c).count();
            let (was, then) = (i.checked_sub(1).map(|k| ch[k]), ch.get(i + n).copied());
            let starts =
                !was.is_some_and(|w| w.is_alphanumeric()) && then.is_some_and(|t| !t.is_whitespace() && t != c);
            if starts || (n >= 2 && c == '*' && then.is_some_and(|t| !t.is_whitespace())) {
                let m = [c; 3];
                let mut from = i + n;
                let mut end = None;
                while let Some(e) = find(from, &m[..n]) {
                    let ok = !ch[e - 1].is_whitespace()
                        && !(n == 1 && ch.get(e + 1) == Some(&c))
                        && (c == '*' || !ch.get(e + n).is_some_and(|a| a.is_alphanumeric()));
                    if ok {
                        end = Some(e);
                        break;
                    }
                    from = e + n + (n == 1 && ch.get(e + 1) == Some(&c)) as usize;
                }
                if let Some(e) = end.filter(|&e| e > i + n) {
                    put(out, &std::mem::take(&mut plain), look);
                    run(&ch[i + n..e], look | [ITALIC, BOLD, BOLD | ITALIC][n - 1], out);
                    i = e + n;
                    continue;
                }
            }
        }
        if c == '[' {
            // a link: its words, then its address
            if let Some(e) = find(i + 1, &[']', '(']) {
                if let Some(z) = find(e + 2, &[')']) {
                    let (words, url) = (&ch[i + 1..e], ch[e + 2..z].iter().collect::<String>());
                    if url.starts_with("http") && !words.contains(&'[') {
                        put(out, &std::mem::take(&mut plain), look);
                        run(words, look, out);
                        let host = url.split("//").nth(1).unwrap_or("").split('/').next().unwrap_or("");
                        let host = host.trim_start_matches("www.");
                        if !host.is_empty() && !out.text.ends_with(host) {
                            put(out, &format!(" ({host})"), look);
                        }
                        i = z + 1;
                        continue;
                    }
                }
            }
        }
        plain.push(c);
        i += 1;
    }
    put(out, &plain, look);
}
