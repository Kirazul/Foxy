//! The small part of Markdown that models put in chat replies, turned into what the chat paints: **bold**,
//! `inline code`, fenced code blocks, bullet and numbered lists, headings (shown bold) and [links](https://…).
//! Pure, so every case is unit-tested. Anything else stays as written.

/// How a run of characters is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Style {
    Bold,
    Code,
    /// A link to this address (https only; other targets stay plain text).
    Link(String),
}

/// A styled run: characters `start..end` of the block's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub style: Style,
}

/// A part of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Prose, with its styled runs (positions count characters).
    Text { text: String, spans: Vec<Span> },
    /// A fenced code block, exactly as written (no trailing newline).
    Code { text: String },
}

/// Split a message into prose and code blocks and resolve the inline marks.
pub fn parse(src: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut prose: Vec<&str> = Vec::new();
    let mut code: Option<Vec<&str>> = None;
    for line in src.lines() {
        let fence = line.trim_start().starts_with("```");
        match (&mut code, fence) {
            (None, true) => {
                flush(&mut blocks, &mut prose);
                code = Some(Vec::new());
            }
            (Some(c), true) => {
                blocks.push(Block::Code { text: c.join("\n") });
                code = None;
            }
            (Some(c), false) => c.push(line),
            (None, false) => prose.push(line),
        }
    }
    if let Some(c) = code {
        // An unclosed fence (a reply cut short): still a code block.
        blocks.push(Block::Code { text: c.join("\n") });
    }
    flush(&mut blocks, &mut prose);
    blocks.retain(|b| match b {
        Block::Text { text, .. } => !text.trim().is_empty(),
        Block::Code { text } => !text.trim().is_empty(),
    });
    blocks
}

fn flush(blocks: &mut Vec<Block>, prose: &mut Vec<&str>) {
    if prose.is_empty() {
        return;
    }
    // Trim blank lines at the ends, keep those inside (paragraphs).
    while prose.first().is_some_and(|l| l.trim().is_empty()) {
        prose.remove(0);
    }
    while prose.last().is_some_and(|l| l.trim().is_empty()) {
        prose.pop();
    }
    let mut text: Vec<char> = Vec::new();
    let mut spans = Vec::new();
    for (i, line) in prose.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        let (body, bold_line) = block_prefix(line, &mut text);
        let start = text.len();
        inline(body, &mut text, &mut spans);
        if bold_line && text.len() > start {
            spans.push(Span { start, end: text.len(), style: Style::Bold });
        }
    }
    prose.clear();
    spans.sort_by_key(|s| s.start);
    blocks.push(Block::Text { text: text.into_iter().collect(), spans });
}

/// A line's list or heading mark: bullets become "• " (indented lists keep their indent), numbers stay, headings
/// lose their #s and are shown bold. Returns the rest of the line and whether it is a heading.
fn block_prefix<'a>(line: &'a str, out: &mut Vec<char>) -> (&'a str, bool) {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    for b in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(b) {
            out.extend(std::iter::repeat_n(' ', indent.min(8)));
            out.extend("• ".chars());
            return (rest, false);
        }
    }
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        return (trimmed[hashes..].trim_start(), true);
    }
    (line, false)
}

/// Inline marks of one line: `code`, **bold** (or __bold__), [text](https://…). Unmatched marks stay as they are.
fn inline(s: &str, out: &mut Vec<char>, spans: &mut Vec<Span>) {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let find = |from: usize, pat: &[char]| (from..c.len().saturating_sub(pat.len() - 1)).find(|&j| c[j..].starts_with(pat));
    while i < c.len() {
        if c[i] == '`'
            && let Some(end) = find(i + 1, &['`'])
            && end > i + 1
        {
            let start = out.len();
            out.extend(&c[i + 1..end]);
            spans.push(Span { start, end: out.len(), style: Style::Code });
            i = end + 1;
            continue;
        }
        if (c[i..].starts_with(&['*', '*']) || c[i..].starts_with(&['_', '_']))
            && let Some(end) = find(i + 2, &[c[i], c[i]])
            && end > i + 2
        {
            let start = out.len();
            // Code inside bold is rare; the bold run's own marks are resolved recursively.
            inline(&c[i + 2..end].iter().collect::<String>(), out, spans);
            spans.push(Span { start, end: out.len(), style: Style::Bold });
            i = end + 2;
            continue;
        }
        // *emphasis*: shown plain (the marks go; there is no italic face in the chat).
        if c[i] == '*'
            && c.get(i + 1).is_some_and(|n| !n.is_whitespace() && *n != '*')
            && let Some(end) = (i + 2..c.len()).find(|&j| c[j] == '*' && !c[j - 1].is_whitespace() && c.get(j + 1) != Some(&'*'))
        {
            inline(&c[i + 1..end].iter().collect::<String>(), out, spans);
            i = end + 1;
            continue;
        }
        if c[i] == '['
            && let Some(close) = find(i + 1, &[']', '('])
            && let Some(paren) = find(close + 2, &[')'])
        {
            let url: String = c[close + 2..paren].iter().collect();
            if url.starts_with("https://") && !url.contains(char::is_whitespace) && close > i + 1 {
                let start = out.len();
                out.extend(&c[i + 1..close]);
                spans.push(Span { start, end: out.len(), style: Style::Link(url) });
                i = paren + 1;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(b: &Block) -> (&str, &[Span]) {
        match b {
            Block::Text { text, spans } => (text, spans),
            Block::Code { .. } => panic!("not prose"),
        }
    }

    #[test]
    fn emphasis_marks_go_and_lone_stars_stay() {
        let b = parse("they become *name (1)*, *name (2)*…");
        assert_eq!(text(&b[0]).0, "they become name (1), name (2)…");
        let b = parse("2 * 3 = 6 and 4 * 5");
        assert_eq!(text(&b[0]).0, "2 * 3 = 6 and 4 * 5");
        let b = parse("**bold** and *soft*");
        assert_eq!(text(&b[0]).0, "bold and soft");
    }

    #[test]
    fn plain_text_passes_through() {
        let b = parse("Done. Notepad is open.");
        assert_eq!(b.len(), 1);
        assert_eq!(text(&b[0]), ("Done. Notepad is open.", &[][..]));
        assert!(parse("").is_empty());
        assert!(parse("\n \n").is_empty());
    }

    #[test]
    fn bold_code_and_links() {
        let b = parse("Run **dir** then `cls`, see [the docs](https://learn.microsoft.com/x).");
        let (t, s) = text(&b[0]);
        assert_eq!(t, "Run dir then cls, see the docs.");
        assert_eq!(s[0], Span { start: 4, end: 7, style: Style::Bold });
        assert_eq!(s[1], Span { start: 13, end: 16, style: Style::Code });
        assert_eq!(s[2], Span { start: 22, end: 30, style: Style::Link("https://learn.microsoft.com/x".into()) });
    }

    #[test]
    fn unmatched_marks_and_unsafe_links_stay_as_written() {
        let b = parse("2 ** 3 = 8, a `tick, [x](javascript:alert(1)), [y](http://plain)");
        let (t, s) = text(&b[0]);
        assert_eq!(t, "2 ** 3 = 8, a `tick, [x](javascript:alert(1)), [y](http://plain)");
        assert!(s.is_empty());
    }

    #[test]
    fn lists_and_headings() {
        let b = parse("## Steps\n- open Paint\n  * pick red\n1. draw");
        let (t, s) = text(&b[0]);
        assert_eq!(t, "Steps\n• open Paint\n  • pick red\n1. draw");
        assert_eq!(s, &[Span { start: 0, end: 5, style: Style::Bold }]);
    }

    #[test]
    fn code_blocks_split_the_message() {
        let b = parse("Try this:\n```powershell\nGet-Date\n  dir\n```\nThen press Enter.");
        assert_eq!(b.len(), 3);
        assert_eq!(text(&b[0]).0, "Try this:");
        assert_eq!(b[1], Block::Code { text: "Get-Date\n  dir".into() });
        assert_eq!(text(&b[2]).0, "Then press Enter.");
        // A reply cut off inside a fence still shows its code.
        assert_eq!(parse("```\nx = 1")[0], Block::Code { text: "x = 1".into() });
    }

    #[test]
    fn nested_bold_code() {
        let b = parse("**use `ls`**");
        let (t, s) = text(&b[0]);
        assert_eq!(t, "use ls");
        assert!(s.contains(&Span { start: 4, end: 6, style: Style::Code }));
        assert!(s.contains(&Span { start: 0, end: 6, style: Style::Bold }));
    }
}
