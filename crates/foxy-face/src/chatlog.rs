//! The chat's conversation as data: its messages, where every character sits once laid out, and what is
//! selected. Pure (no Win32), so hit-testing, word and message boundaries, links and the copied text are all
//! unit-tested; `popup.rs` measures text and paints.

use std::collections::VecDeque;

/// How a log line is shown, picked from its prefix (see [`crate::FaceCmd::Log`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// "you: " or "> ": the user's request, in a raised box.
    User,
    /// "foxy: ": Foxy talking.
    Foxy,
    /// "✓ " / "ok: ": a result that worked.
    Ok,
    /// "✗ " / "error: ": a result that failed.
    Fail,
    /// "? ": an approval request.
    Ask,
    /// Anything else ("· " optional): a step.
    #[default]
    Step,
    /// A fenced code block inside one of Foxy's messages (monospace, in a box, with a copy button).
    Code,
}

pub fn classify(line: &str) -> (Kind, String) {
    let l = line.trim();
    let strip = |p: &str| l.get(p.len()..).map(|s| s.trim().to_string());
    let lower = l.to_lowercase();
    for (p, k) in [
        ("you:", Kind::User),
        (">", Kind::User),
        ("foxy:", Kind::Foxy),
        ("✓", Kind::Ok),
        ("ok:", Kind::Ok),
        ("✗", Kind::Fail),
        ("error:", Kind::Fail),
        ("?", Kind::Ask),
        ("·", Kind::Step),
        ("- ", Kind::Step),
        ("• ", Kind::Step),
    ] {
        if lower.starts_with(p) {
            return (k, strip(p).unwrap_or_default());
        }
    }
    (Kind::Step, l.to_string())
}

/// One message. `id`s only grow, so a position stays valid while older messages are dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    /// The text, line breaks as `\n`.
    pub text: String,
    /// The same, as characters (positions count characters).
    pub chars: Vec<char>,
    /// Bold, code and link runs (see [`crate::md`]).
    pub spans: Vec<crate::md::Span>,
    /// When it arrived (seconds since 1970).
    pub at: u64,
    /// It continues the message before it (a paragraph after a code block): no avatar of its own.
    pub cont: bool,
}

/// A caret position: character `ch` (0..=len) of message `id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub id: u64,
    pub ch: usize,
}

/// A selection from where the mouse went down (`anchor`) to where it is (`head`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sel {
    pub anchor: Pos,
    pub head: Pos,
}

impl Sel {
    pub fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The selected characters of message `id` (`len` characters long), if any.
    pub fn range_in(&self, id: u64, len: usize) -> Option<(usize, usize)> {
        let (a, b) = self.ordered();
        if id < a.id || id > b.id {
            return None;
        }
        let s = if id == a.id { a.ch.min(len) } else { 0 };
        let e = if id == b.id { b.ch.min(len) } else { len };
        (s < e || (id != b.id && len == 0)).then_some((s, e))
    }
}

/// The messages, newest last, at most `max`.
#[derive(Default)]
pub struct Log {
    pub entries: VecDeque<Entry>,
    next: u64,
    /// The lines as they arrived, with their time: what the chat history keeps across restarts.
    pub lines: VecDeque<(u64, String)>,
}

/// Seconds since 1970, now.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Log {
    /// Add a message (a log line with its prefix). Returns false for an empty one.
    pub fn push(&mut self, line: &str, max: usize) -> bool {
        self.push_at(line, max, now())
    }

    /// [`Log::push`] for a message that arrived at `at` (seconds since 1970). Foxy's Markdown is resolved here: a
    /// reply with a code block becomes several entries (prose, code, prose).
    pub fn push_at(&mut self, line: &str, max: usize, at: u64) -> bool {
        let (kind, text) = classify(line);
        if text.is_empty() {
            return false;
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let blocks = if kind == Kind::User {
            vec![crate::md::Block::Text { text, spans: Vec::new() }]
        } else {
            crate::md::parse(&text)
        };
        if blocks.is_empty() {
            return false;
        }
        for (i, b) in blocks.into_iter().enumerate() {
            let (k, text, spans) = match b {
                crate::md::Block::Text { text, spans } => (if i == 0 || kind != Kind::Foxy { kind } else { Kind::Foxy }, text, spans),
                crate::md::Block::Code { text } => (Kind::Code, text, Vec::new()),
            };
            let chars = text.chars().collect();
            self.entries.push_back(Entry { id: self.next, kind: k, text, chars, spans, at, cont: i > 0 });
            self.next += 1;
        }
        while self.entries.len() > max {
            self.entries.pop_front();
        }
        self.lines.push_back((at, line.trim().to_string()));
        while self.lines.len() > max {
            self.lines.pop_front();
        }
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lines.clear();
    }

    /// The links of message `e`: its Markdown links and the bare https addresses in its text, as (start, end, url).
    pub fn links_of(e: &Entry) -> Vec<(usize, usize, String)> {
        let mut out: Vec<(usize, usize, String)> = e
            .spans
            .iter()
            .filter_map(|s| match &s.style {
                crate::md::Style::Link(u) => Some((s.start, s.end, u.clone())),
                _ => None,
            })
            .collect();
        for (a, b) in links(&e.chars) {
            if !out.iter().any(|&(s, t, _)| a < t && b > s) {
                out.push((a, b, e.chars[a..b].iter().collect()));
            }
        }
        out
    }

    pub fn get(&self, id: u64) -> Option<&Entry> {
        let first = self.entries.front()?.id;
        self.entries.get(id.checked_sub(first)? as usize)
    }

    /// The selection, with ends that point at dropped messages moved to the oldest one kept.
    pub fn clamp(&self, sel: Sel) -> Option<Sel> {
        let first = self.entries.front()?;
        let last = self.entries.back()?;
        let fix = |p: Pos| {
            if p.id < first.id {
                Pos { id: first.id, ch: 0 }
            } else if p.id > last.id {
                Pos { id: last.id, ch: last.chars.len() }
            } else {
                p
            }
        };
        let s = Sel { anchor: fix(sel.anchor), head: fix(sel.head) };
        (!s.is_empty()).then_some(s)
    }

    /// The text of a selection, ready for the clipboard: each message's part, messages separated by a blank line
    /// (steps and results, which read as one list, by a single line break). Windows line endings.
    pub fn copy_text(&self, sel: Sel) -> String {
        let (a, b) = sel.ordered();
        let mut out = String::new();
        let mut prev: Option<Kind> = None;
        for e in &self.entries {
            if e.id < a.id || e.id > b.id {
                continue;
            }
            let Some((s, t)) = sel.range_in(e.id, e.chars.len()) else { continue };
            if let Some(p) = prev {
                out.push_str(if is_status(p) && is_status(e.kind) { "\n" } else { "\n\n" });
            }
            out.extend(&e.chars[s..t]);
            prev = Some(e.kind);
        }
        out.replace('\n', "\r\n")
    }

    /// Everything, as [`Log::copy_text`] copies it.
    pub fn all(&self) -> Option<Sel> {
        let (f, l) = (self.entries.front()?, self.entries.back()?);
        Some(Sel { anchor: Pos { id: f.id, ch: 0 }, head: Pos { id: l.id, ch: l.chars.len() } })
    }

    /// The whole of message `id`.
    pub fn message(&self, id: u64) -> Option<Sel> {
        let e = self.get(id)?;
        Some(Sel { anchor: Pos { id, ch: 0 }, head: Pos { id, ch: e.chars.len() } })
    }
}

/// The chat history as saved: one `<seconds> <line>` per message, newlines inside a message escaped. Lines that
/// look like they hold a secret (an API key pasted into the chat) are left out.
pub fn save_history(lines: &VecDeque<(u64, String)>) -> String {
    let mut out = String::new();
    for (at, l) in lines {
        if looks_secret(l) {
            continue;
        }
        out.push_str(&format!("{at} {}\n", l.replace('\\', "\\\\").replace('\n', "\\n")));
    }
    out
}

/// [`save_history`]'s text, back as lines (bad lines are skipped).
pub fn load_history(s: &str) -> Vec<(u64, String)> {
    s.lines()
        .filter_map(|l| {
            let (at, rest) = l.split_once(' ')?;
            let mut text = String::with_capacity(rest.len());
            let mut it = rest.chars();
            while let Some(c) = it.next() {
                match (c, c == '\\') {
                    (_, true) => match it.next() {
                        Some('n') => text.push('\n'),
                        Some(o) => text.push(o),
                        None => {}
                    },
                    _ => text.push(c),
                }
            }
            Some((at.parse().ok()?, text))
        })
        .collect()
}

/// A word that looks like an API key or token: a known key prefix, or 32+ characters of letters, digits and
/// `-_` with both letters and digits.
pub fn looks_secret(s: &str) -> bool {
    s.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '=' | ':'))
        .any(|w| {
            let known = ["sk-", "sk_", "AIza", "ghp_", "gho_", "github_pat_", "xox", "hf_", "glpat-", "AKIA"].iter().any(|p| w.starts_with(p) && w.len() >= 20);
            let long = w.len() >= 32
                && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && w.chars().any(|c| c.is_ascii_digit())
                && w.chars().any(|c| c.is_ascii_alphabetic());
            known || long
        })
}

fn is_status(k: Kind) -> bool {
    matches!(k, Kind::Step | Kind::Ok | Kind::Fail)
}

/// What a character is, for word selection and Ctrl+Backspace.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Word,
    Space,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_alphanumeric() || c == '_' || c == '\'' || c == '’' {
        Class::Word
    } else if c.is_whitespace() {
        Class::Space
    } else {
        Class::Punct
    }
}

/// The word around character `i` (double-click): a run of letters and digits, of spaces, or one punctuation
/// mark. At the very end, the word before.
pub fn word_at(chars: &[char], i: usize) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let i = i.min(chars.len() - 1);
    let k = class(chars[i]);
    if k == Class::Punct {
        return (i, i + 1);
    }
    let mut s = i;
    while s > 0 && class(chars[s - 1]) == k {
        s -= 1;
    }
    let mut e = i + 1;
    while e < chars.len() && class(chars[e]) == k {
        e += 1;
    }
    (s, e)
}

/// Where Ctrl+Backspace deletes back to from `i`: over spaces, then over one word (or one run of punctuation).
pub fn word_start_before(chars: &[char], i: usize) -> usize {
    let mut j = i.min(chars.len());
    while j > 0 && class(chars[j - 1]) == Class::Space {
        j -= 1;
    }
    if j == 0 {
        return 0;
    }
    let k = class(chars[j - 1]);
    while j > 0 && class(chars[j - 1]) == k {
        j -= 1;
    }
    j
}

/// Web links in `chars` (`http://` or `https://` up to the next space, without trailing punctuation), as
/// character ranges.
pub fn links(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    let starts = |at: usize, p: &str| p.chars().enumerate().all(|(k, c)| chars.get(at + k).is_some_and(|x| x.eq_ignore_ascii_case(&c)));
    while i < chars.len() {
        let boundary = i == 0 || !chars[i - 1].is_alphanumeric();
        let scheme = if starts(i, "https://") {
            8
        } else if starts(i, "http://") {
            7
        } else {
            0
        };
        if boundary && scheme > 0 {
            let mut e = i + scheme;
            while e < chars.len() && !chars[e].is_whitespace() && !matches!(chars[e], '<' | '>' | '"' | '“' | '”') {
                e += 1;
            }
            // Trailing punctuation belongs to the sentence; a closing bracket only if it opens in the link.
            while e > i + scheme {
                let c = chars[e - 1];
                let opens = |o: char| chars[i..e - 1].contains(&o);
                let drop = matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '’' | '»')
                    || (c == ')' && !opens('('))
                    || (c == ']' && !opens('['));
                if !drop {
                    break;
                }
                e -= 1;
            }
            if e > i + scheme {
                out.push((i, e));
            }
            i = e.max(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

/// Greedy word wrap of `chars` at `max_w`, as (first character, length) per line. Breaks after spaces (a space
/// at a break belongs to neither line); a word wider than a line is broken by characters; `\n` always breaks.
/// `width` measures a run of characters.
pub fn wrap(chars: &[char], max_w: i32, mut width: impl FnMut(&[char]) -> i32) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut para = 0;
    loop {
        let end = chars[para..].iter().position(|&c| c == '\n').map_or(chars.len(), |k| para + k);
        let mut start = para;
        loop {
            if start >= end {
                lines.push((start, 0));
                break;
            }
            if width(&chars[start..end]) <= max_w {
                lines.push((start, end - start));
                break;
            }
            // Longest prefix that fits, then back to the last space in it.
            let (mut lo, mut hi) = (start + 1, end);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if width(&chars[start..mid]) <= max_w { lo = mid } else { hi = mid - 1 }
            }
            let fit = lo.max(start + 1);
            let brk = (start + 1..=fit.min(end - 1)).rev().find(|&k| chars[k] == ' ' && chars[k - 1] != ' ');
            match brk {
                Some(k) if chars[k] == ' ' => {
                    lines.push((start, k - start));
                    start = k + 1;
                }
                _ if chars.get(fit) == Some(&' ') => {
                    lines.push((start, fit - start));
                    start = fit + 1;
                }
                _ => {
                    lines.push((start, fit - start));
                    start = fit;
                }
            }
        }
        if end >= chars.len() {
            break;
        }
        para = end + 1;
    }
    lines
}

/// One laid-out line: characters `start..start + len` of its message, drawn at (x, y) in the log's content
/// (y grows down from the top of the conversation). `stops[k]` is the x of the boundary before character k,
/// relative to `x` (`len + 1` entries).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub start: usize,
    pub len: usize,
    pub x: i32,
    pub y: i32,
    pub h: i32,
    pub stops: Vec<i32>,
}

impl Line {
    pub fn w(&self) -> i32 {
        self.stops.last().copied().unwrap_or(0)
    }

    /// The boundary nearest to x (as a character index of the message).
    pub fn at_x(&self, x: i32) -> usize {
        let rx = x - self.x;
        let mut best = 0;
        for k in 1..self.stops.len() {
            if (self.stops[k] - rx).abs() < (self.stops[best] - rx).abs() {
                best = k;
            }
        }
        self.start + best
    }

    /// x of character boundary `ch` of the message (clamped to this line).
    pub fn x_of(&self, ch: usize) -> i32 {
        let k = ch.saturating_sub(self.start).min(self.len);
        self.x + self.stops.get(k).copied().unwrap_or(0)
    }
}

/// One laid-out message.
#[derive(Clone, Debug, Default)]
pub struct Item {
    pub id: u64,
    pub kind: Kind,
    /// Top and height of the whole message (bubble, avatar and action row included), content coordinates.
    pub top: i32,
    pub h: i32,
    pub lines: Vec<Line>,
}

/// The conversation laid out at one width.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub items: Vec<Item>,
    /// Height of everything.
    pub total: i32,
}

impl Layout {
    /// The caret position nearest to content point (x, y): above everything is the very start, below is the
    /// end, between messages the nearer edge.
    pub fn nearest(&self, x: i32, y: i32) -> Option<Pos> {
        let first = self.items.first()?;
        let last = self.items.last()?;
        let item = self
            .items
            .iter()
            .find(|it| y < it.top + it.h)
            .unwrap_or(last);
        if y < first.top {
            return Some(Pos { id: first.id, ch: 0 });
        }
        if item.lines.is_empty() {
            return Some(Pos { id: item.id, ch: 0 });
        }
        // Inside the message's box but above its first line or below its last: its start / end.
        let line = item.lines.iter().find(|l| y < l.y + l.h).unwrap_or(item.lines.last()?);
        if y < item.top {
            // In the gap above this message: the end of the one before.
            let i = self.items.iter().position(|it| it.id == item.id)?;
            if i > 0 {
                let prev = &self.items[i - 1];
                let end = prev.lines.last().map_or(0, |l| l.start + l.len);
                return Some(Pos { id: prev.id, ch: end });
            }
        }
        if y >= item.top + item.h {
            let end = item.lines.last().map_or(0, |l| l.start + l.len);
            return Some(Pos { id: item.id, ch: end });
        }
        Some(Pos { id: item.id, ch: line.at_x(x) })
    }

    /// The line under content point (x, y), only if the point is over its text (for the I-beam and links).
    pub fn over_text(&self, x: i32, y: i32) -> Option<(&Item, &Line)> {
        for it in &self.items {
            if y < it.top || y >= it.top + it.h {
                continue;
            }
            for l in &it.lines {
                if y >= l.y && y < l.y + l.h && x >= l.x - 2 && x <= l.x + l.w() + 2 {
                    return Some((it, l));
                }
            }
        }
        None
    }

    /// The message whose box holds content point (x, y).
    pub fn item_at(&self, y: i32) -> Option<&Item> {
        self.items.iter().find(|it| y >= it.top && y < it.top + it.h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cs(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    /// Every character 10 px wide.
    fn w10(c: &[char]) -> i32 {
        c.len() as i32 * 10
    }

    fn lines(s: &str, max: i32) -> Vec<String> {
        let c = cs(s);
        wrap(&c, max, w10).into_iter().map(|(a, n)| c[a..a + n].iter().collect()).collect()
    }

    #[test]
    fn log_prefixes() {
        assert_eq!(classify("you: open mail"), (Kind::User, "open mail".into()));
        assert_eq!(classify("foxy: On it."), (Kind::Foxy, "On it.".into()));
        assert_eq!(classify("✓ Sent"), (Kind::Ok, "Sent".into()));
        assert_eq!(classify("error: no window"), (Kind::Fail, "no window".into()));
        assert_eq!(classify("? Send to 6 people"), (Kind::Ask, "Send to 6 people".into()));
        assert_eq!(classify("· Clicking Send"), (Kind::Step, "Clicking Send".into()));
        assert_eq!(classify("Opening Outlook"), (Kind::Step, "Opening Outlook".into()));
    }

    #[test]
    fn wrapping_keeps_every_character_in_order() {
        assert_eq!(lines("hello world", 200), ["hello world"]);
        assert_eq!(lines("hello world", 60), ["hello", "world"]);
        assert_eq!(lines("abcdefghij", 40), ["abcd", "efgh", "ij"], "a long word breaks by characters");
        assert_eq!(lines("a\n\nb", 100), ["a", "", "b"], "line breaks are kept, empty lines too");
        assert_eq!(lines("", 100), [""]);
        // Offsets always point back into the text: only the spaces at a break are skipped.
        let s = "the quick brown fox jumps over the lazy dog";
        let c = cs(s);
        let mut covered = 0;
        for (a, n) in wrap(&c, 95, w10) {
            assert!(a >= covered, "lines never overlap");
            assert!(c[covered..a].iter().all(|&ch| ch == ' '), "only spaces between lines");
            covered = a + n;
        }
        assert_eq!(covered, c.len());
    }

    #[test]
    fn words_spaces_and_punctuation() {
        let c = cs("Open notepad, please: it's fine");
        let word = |i| {
            let (a, b) = word_at(&c, i);
            c[a..b].iter().collect::<String>()
        };
        assert_eq!(word(0), "Open");
        assert_eq!(word(6), "notepad");
        assert_eq!(word(12), ",");
        assert_eq!(word(4), " ");
        assert_eq!(word(24), "it's", "an apostrophe stays in the word");
        assert_eq!(word(99), "fine", "past the end: the last word");
        assert_eq!(word_at(&[], 3), (0, 0));
        assert_eq!(word_start_before(&c, 12), 5, "Ctrl+Backspace deletes 'notepad'");
        assert_eq!(word_start_before(&c, 13), 12, "then the comma");
        assert_eq!(word_start_before(&cs("go   "), 5), 0, "spaces, then the word");
        assert_eq!(word_start_before(&c, 0), 0);
    }

    #[test]
    fn links_without_trailing_punctuation() {
        let c = cs("See https://example.com/a?b=1. Or (http://localhost:4312/x) and https://en.wikipedia.org/wiki/Fox_(disambiguation)!");
        let found: Vec<String> = links(&c).into_iter().map(|(a, b)| c[a..b].iter().collect()).collect();
        assert_eq!(found, ["https://example.com/a?b=1", "http://localhost:4312/x", "https://en.wikipedia.org/wiki/Fox_(disambiguation)"]);
        assert!(links(&cs("nohttps://x.com")).is_empty(), "only at a word start");
        assert!(links(&cs("https:// alone")).is_empty());
    }

    fn log(lines: &[&str]) -> Log {
        let mut l = Log::default();
        for s in lines {
            l.push(s, 300);
        }
        l
    }

    #[test]
    fn copy_text_across_messages() {
        let l = log(&["you: open notepad", "foxy: On it.\nOne moment.", "· Opening Notepad", "✓ Done"]);
        let all = l.all().unwrap();
        assert_eq!(l.copy_text(all), "open notepad\r\n\r\nOn it.\r\nOne moment.\r\n\r\nOpening Notepad\r\nDone");
        let part = Sel { anchor: Pos { id: 0, ch: 5 }, head: Pos { id: 1, ch: 2 } };
        assert_eq!(l.copy_text(part), "notepad\r\n\r\nOn");
        let backwards = Sel { anchor: part.head, head: part.anchor };
        assert_eq!(l.copy_text(backwards), "notepad\r\n\r\nOn", "dragging up copies the same");
        assert_eq!(l.copy_text(l.message(2).unwrap()), "Opening Notepad");
        let end_of_first = Sel { anchor: Pos { id: 0, ch: 12 }, head: Pos { id: 1, ch: 0 } };
        assert_eq!(l.copy_text(end_of_first), "", "nothing selected inside either message");
    }

    #[test]
    fn selection_survives_new_and_dropped_messages() {
        let mut l = Log::default();
        for i in 0..5 {
            l.push(&format!("foxy: message {i}"), 3);
        }
        assert_eq!(l.entries.front().unwrap().id, 2);
        let sel = Sel { anchor: Pos { id: 0, ch: 3 }, head: Pos { id: 3, ch: 4 } };
        let kept = l.clamp(sel).unwrap();
        assert_eq!(kept.anchor, Pos { id: 2, ch: 0 }, "a dropped start moves to the oldest message kept");
        assert_eq!(l.copy_text(kept), "message 2\r\n\r\nmess");
        l.push("foxy: newer", 3);
        assert_eq!(l.copy_text(l.clamp(kept).unwrap()), "mess", "message 2 dropped too: only message 3's part is left");
        assert_eq!(l.get(4).map(|e| e.text.as_str()), Some("message 4"));
        assert!(l.get(1).is_none());
        assert!(l.clamp(Sel { anchor: Pos { id: 0, ch: 0 }, head: Pos { id: 1, ch: 2 } }).is_none(), "all of it dropped");
    }

    fn line(start: usize, len: usize, x: i32, y: i32) -> Line {
        Line { start, len, x, y, h: 20, stops: (0..=len as i32).map(|k| k * 10).collect() }
    }

    fn layout() -> Layout {
        // Message 7: two lines at y 0 and 20 (x 30); message 8: one line at y 60 (x 100).
        Layout {
            items: vec![
                Item { id: 7, kind: Kind::Foxy, top: 0, h: 40, lines: vec![line(0, 5, 30, 0), line(6, 4, 30, 20)] },
                Item { id: 8, kind: Kind::User, top: 56, h: 28, lines: vec![line(0, 3, 100, 60)] },
            ],
            total: 84,
        }
    }

    #[test]
    fn hit_testing_finds_the_nearest_caret() {
        let l = layout();
        assert_eq!(l.nearest(30, 5), Some(Pos { id: 7, ch: 0 }));
        assert_eq!(l.nearest(54, 5), Some(Pos { id: 7, ch: 2 }), "nearest boundary, rounding");
        assert_eq!(l.nearest(56, 5), Some(Pos { id: 7, ch: 3 }));
        assert_eq!(l.nearest(500, 5), Some(Pos { id: 7, ch: 5 }), "right of a line: its end");
        assert_eq!(l.nearest(0, 25), Some(Pos { id: 7, ch: 6 }), "left of the second line: its start");
        assert_eq!(l.nearest(45, -50), Some(Pos { id: 7, ch: 0 }), "above everything: the start");
        assert_eq!(l.nearest(45, 48), Some(Pos { id: 7, ch: 10 }), "in the gap: the end of the message above");
        assert_eq!(l.nearest(120, 65), Some(Pos { id: 8, ch: 2 }));
        assert_eq!(l.nearest(0, 999), Some(Pos { id: 8, ch: 3 }), "below everything: the end");
        assert!(Layout::default().nearest(0, 0).is_none());
    }

    #[test]
    fn text_hits_only_over_text() {
        let l = layout();
        assert!(l.over_text(40, 5).is_some());
        assert!(l.over_text(90, 5).is_none(), "right of the text: no I-beam");
        assert_eq!(l.over_text(105, 62).map(|(i, _)| i.id), Some(8));
        assert_eq!(l.item_at(70).map(|i| i.id), Some(8));
        assert!(l.item_at(45).is_none());
        let ln = &l.items[0].lines[1];
        assert_eq!((ln.x_of(6), ln.x_of(8), ln.x_of(99)), (30, 50, 70));
    }

    #[test]
    fn selected_ranges_per_message() {
        let s = Sel { anchor: Pos { id: 3, ch: 4 }, head: Pos { id: 1, ch: 2 } };
        assert_eq!(s.range_in(1, 10), Some((2, 10)));
        assert_eq!(s.range_in(2, 6), Some((0, 6)));
        assert_eq!(s.range_in(3, 10), Some((0, 4)));
        assert_eq!(s.range_in(4, 10), None);
        assert_eq!(s.range_in(0, 10), None);
        assert!(Sel { anchor: Pos { id: 1, ch: 1 }, head: Pos { id: 1, ch: 1 } }.is_empty());
    }

    #[test]
    fn markdown_replies_become_styled_entries() {
        let mut log = Log::default();
        assert!(log.push_at("foxy: Use **this**:\n```\ndir /b\n```\nDone.", 50, 7));
        let kinds: Vec<Kind> = log.entries.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::Foxy, Kind::Code, Kind::Foxy]);
        assert_eq!(log.entries[0].text, "Use this:");
        assert_eq!(log.entries[1].text, "dir /b");
        assert!(log.entries.iter().all(|e| e.at == 7));
        assert_eq!(log.lines.len(), 1, "one line kept for the history");
        // The user's own words are never reinterpreted.
        log.push("you: compute 2**3**4", 50);
        assert_eq!(log.entries.back().unwrap().text, "compute 2**3**4");
    }

    #[test]
    fn history_round_trips_and_never_keeps_keys() {
        let mut log = Log::default();
        log.push_at("you: line one\nline \\two", 50, 100);
        log.push_at("foxy: ok", 50, 101);
        log.push_at("you: my key is sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789", 50, 102);
        let saved = save_history(&log.lines);
        assert!(!saved.contains("sk-ant"), "keys are not written to disk");
        let back = load_history(&saved);
        assert_eq!(back, vec![(100, "you: line one\nline \\two".to_string()), (101, "foxy: ok".to_string())]);
        assert!(load_history("garbage\n12x hello\n").is_empty());
        assert!(looks_secret("token=ghp_0123456789abcdefghij0123"));
        assert!(!looks_secret("Open https://example.com/some/long/path-name-without-digits"));
        assert!(!looks_secret("Which Windows version is this PC running?"));
    }

    #[test]
    fn markdown_links_are_links() {
        let mut log = Log::default();
        log.push("foxy: See [docs](https://a.example/x) or https://b.example", 50);
        let e = log.entries.back().unwrap();
        let l = Log::links_of(e);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], (4, 8, "https://a.example/x".to_string()));
        assert_eq!(l[1].2, "https://b.example");
    }
}
