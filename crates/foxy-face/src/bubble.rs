//! The speech bubble: a small layered window on the screen-centre side of Foxy, with a tail pointing at him.
//!
//! - Text: the UI face at 14 DIP on a 20 DIP line, at most 300 DIP wide, **bold** and `code` (on a soft chip) like
//!   the chat; other Markdown shows as plain text. Right-to-left text is right-aligned and read right to left;
//!   Chinese and Japanese wrap between characters. More than five lines are cut after four with "…" and an
//!   "Open chat" link.
//! - Motion: it grows in from its tail and fades (180 ms), types out (14 ms a character, the whole text within
//!   1.2 s), stays for a reading time that follows the number of words, then shrinks and fades out (140 ms).
//!   A bubble that opens the chat ([`say_with`]) stays until clicked or replaced (20 s at most).
//! - Clicks: it is click-through unless [`crate::hit::may_take_clicks`] allows clicks (never while Foxy's own
//!   pointer is near or while he drives the real one). A click dismisses it; the link, or any click on a bubble
//!   that opens the chat, opens the full chat.
//! - It only shows while Foxy sits still: it fades while he moves and comes back after (its timers pause meanwhile).
//!
//! While the user talks to Foxy with the chat closed, it shows "Listening…" with small live level bars instead,
//! then a short wait while the words are turned into text.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use foxy_core::Rect;
use foxy_core::i18n::{self, Msg};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_LEFT, DT_RIGHT, DT_RTLREADING};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetWindowLongPtrW, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_SETCURSOR, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::anim::Bezier;
use crate::edge::Edge;
use crate::gfx::{self, RectF};
use crate::md::{self, Block, Style};
use crate::overlay::Anchor;
use crate::text;
use crate::theme::{self, ACCENT, ACCENT_PRESSED, Theme};
use crate::ui;
use crate::win::{self, Dib, Font};

/// Typing: at most this long per character...
const TYPE_MS: f64 = 14.0;
/// ...and the whole text within this (long texts type faster).
const TYPE_MAX_MS: f64 = 1200.0;
/// Reading time after the typing: a base plus the words at a relaxed reading pace, clamped.
const READ_BASE_MS: f64 = 1200.0;
const READ_WPM: f64 = 230.0;
const READ_MIN_MS: f64 = 2500.0;
const READ_MAX_MS: f64 = 10_000.0;
/// A cut text leaves time to reach for "Open chat".
const READ_LINK_MS: f64 = 2000.0;
/// A bubble that opens the chat stays at most this long.
const REACH_MS: f64 = 20_000.0;
/// The pointer resting on the bubble keeps it at least this much longer.
const HOVER_KEEP: Duration = Duration::from_millis(1500);
/// Grow in and fade in; shrink and fade out.
const IN_MS: f64 = 180.0;
const OUT_MS: f64 = 140.0;
const IN_SCALE: f64 = 0.94;
const OUT_SCALE: f64 = 0.96;
/// Fast start, soft landing (the scale); the fades use [`crate::anim::EASE_OUT`] and this ease-in.
const EASE_GROW: Bezier = Bezier::new(0.2, 0.8, 0.3, 1.0);
const EASE_IN: Bezier = Bezier::new(0.4, 0.0, 1.0, 1.0);
/// Longer texts are cut after `MAX_LINES - 1` lines, with "…" and an "Open chat" row.
const MAX_LINES: usize = 5;
/// Sizes in DIPs.
const FONT_DIP: f64 = 14.0;
const CODE_DIP: f64 = 13.0;
const LINE_DIP: f64 = 20.0;
const MAX_W_DIP: f64 = 300.0;
const PAD_DIP: (f64, f64) = (14.0, 10.0);
const RADIUS_DIP: f64 = 12.0;
/// Room around the body for the shadow (and the tail).
const MARGIN_DIP: f64 = 20.0;
const TAIL_DIP: (f64, f64) = (7.0, 7.0);
const CHIP_PAD_DIP: f64 = 3.0;
/// How close Foxy's own pointer may come before the bubble stops taking clicks.
const CLICK_MARGIN_DIP: f64 = 32.0;
/// While shown: re-check the click policy and the reading time this often (the frames stop once typed).
const HOLD_TIMER: usize = 1;
const HOLD_MS: u32 = 100;
/// How tall each level bar may grow, as a share of the line.
const BAR_SHAPE: [f32; 4] = [0.55, 1.0, 0.8, 0.45];
/// The bars move at about this many frames a second.
const BAR_FPS: u128 = 20;

/// What the bubble shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Foxy's words, typed out.
    Words,
    /// The user is talking: "Listening…" and the level bars.
    Listening,
    /// The take is being transcribed.
    Transcribing,
}

/// How a character is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sty {
    Plain,
    Bold,
    Code,
}

/// The words to show: characters and their styles.
#[derive(Clone, Debug, Default, PartialEq)]
struct Rich {
    chars: Vec<char>,
    sty: Vec<Sty>,
}

impl Rich {
    fn push(&mut self, c: char, s: Sty) {
        self.chars.push(c);
        self.sty.push(s);
    }

    fn plain(s: &str) -> Rich {
        let chars: Vec<char> = s.chars().collect();
        Rich { sty: vec![Sty::Plain; chars.len()], chars }
    }

    fn string(&self, a: usize, b: usize) -> String {
        self.chars[a..b].iter().collect()
    }
}

/// Pure: a reply's Markdown as the bubble shows it (the chat's parser): bold and inline code keep their style,
/// code blocks show as code, links as their text, headings bold; blank lines go (no room for paragraphs).
fn rich(src: &str) -> Rich {
    let mut r = Rich::default();
    for b in md::parse(src) {
        if !r.chars.is_empty() {
            r.push('\n', Sty::Plain);
        }
        match b {
            Block::Text { text, spans } => {
                let base = r.chars.len();
                text.chars().for_each(|c| r.push(c, Sty::Plain));
                for sp in spans {
                    let s = match sp.style {
                        Style::Bold => Sty::Bold,
                        Style::Code => Sty::Code,
                        Style::Link(_) => continue,
                    };
                    for k in base + sp.start..(base + sp.end).min(r.sty.len()) {
                        if r.sty[k] != Sty::Code {
                            r.sty[k] = s;
                        }
                    }
                }
            }
            Block::Code { text } => text.chars().for_each(|c| r.push(c, if c == '\n' { Sty::Plain } else { Sty::Code })),
        }
    }
    // Tabs as spaces; no empty lines.
    let mut out = Rich::default();
    for (c, s) in r.chars.into_iter().zip(r.sty) {
        let c = if c == '\t' { ' ' } else { c };
        if c == '\n' && out.chars.last().is_none_or(|&l| l == '\n') {
            continue;
        }
        out.push(c, s);
    }
    while out.chars.last() == Some(&'\n') {
        out.chars.pop();
        out.sty.pop();
    }
    out
}

/// Pure: how long typing `n` characters takes.
fn typing_ms(n: usize) -> f64 {
    (n as f64 * TYPE_MS).min(TYPE_MAX_MS)
}

/// Pure: how many of `n` characters are typed `elapsed` ms after typing started.
fn typed(n: usize, elapsed: f64) -> usize {
    let total = typing_ms(n);
    if total <= 0.0 {
        return n;
    }
    ((elapsed.max(0.0) / total * n as f64).floor() as usize + 1).min(n)
}

/// Pure: how many words `chars` holds, for the reading time. Chinese and Japanese count two characters a word.
fn words(chars: &[char]) -> f64 {
    let s: String = chars.iter().collect();
    s.split_whitespace()
        .map(|w| {
            let cjk = w.chars().filter(|&c| text::is_cjk(c) && c.is_alphanumeric()).count() as f64;
            let other = w.chars().any(|c| c.is_alphanumeric() && !text::is_cjk(c));
            cjk / 2.0 + if other { 1.0 } else { 0.0 }
        })
        .sum()
}

/// Pure: how long the bubble stays once typed, for `words` words (and a link to reach for).
fn read_ms(words: f64, link: bool) -> f64 {
    (READ_BASE_MS + words * 60_000.0 / READ_WPM).clamp(READ_MIN_MS, READ_MAX_MS) + if link { READ_LINK_MS } else { 0.0 }
}

/// Pure: opacity (0..1) and scale `ms` into the grow-in.
fn fade_in(ms: f64) -> (f64, f64) {
    let t = (ms / IN_MS).clamp(0.0, 1.0);
    (crate::anim::EASE_OUT.ease(t), IN_SCALE + (1.0 - IN_SCALE) * EASE_GROW.ease(t))
}

/// Pure: opacity (0..1) and scale `ms` into the shrink-out.
fn fade_out(ms: f64) -> (f64, f64) {
    let t = EASE_IN.ease((ms / OUT_MS).clamp(0.0, 1.0));
    (1.0 - t, 1.0 - (1.0 - OUT_SCALE) * t)
}

/// Pure: of `n` wrapped lines, how many show, and whether the rest is cut (then the last shown one ends in "…"
/// and an "Open chat" row follows).
fn keep_lines(n: usize) -> (usize, bool) {
    if n <= MAX_LINES { (n, false) } else { (MAX_LINES - 1, true) }
}

/// Pure: how many characters of the line `start..start + len` stay when it must end in "…" (`ell_w` wide) within
/// `max_w`: cut at a space when one is near, without trailing spaces or punctuation.
fn cut_for_ellipsis(chars: &[char], start: usize, len: usize, max_w: i32, ell_w: i32, mut width: impl FnMut(usize, usize) -> i32) -> usize {
    let mut n = len;
    while n > 0 && width(start, start + n) + ell_w > max_w {
        n -= 1;
    }
    // Mid-word: back to the last space, if it is in the second half of the line.
    if chars.get(start + n).is_some_and(|c| !c.is_whitespace())
        && let Some(sp) = (n / 2..n).rev().find(|&k| chars[start + k] == ' ')
    {
        n = sp;
    }
    while n > 0 && matches!(chars[start + n - 1], ' ' | ',' | ';' | ':' | '.' | '-' | '、' | '，' | '。' | '،' | '؛') {
        n -= 1;
    }
    n
}

/// A run of one style on a line, at `x` (relative to the text box) and `w` wide.
#[derive(Clone, Debug)]
struct Run {
    start: usize,
    end: usize,
    sty: Sty,
    x: i32,
    w: i32,
}

#[derive(Clone, Debug)]
struct Line {
    start: usize,
    len: usize,
    /// Left of the line in the text box (right-aligned lines start further in).
    x: i32,
    w: i32,
    /// Its styled runs, left to right (empty for right-to-left text, drawn whole).
    runs: Vec<Run>,
}

/// The fonts at one DPI (in the face for the text's script) and the line metrics that go with them.
struct Fonts {
    dpi: u32,
    face: Option<&'static str>,
    ui: Font,
    semi: Font,
    mono: Font,
    /// Line pitch, and where the UI font's glyph box starts in a line.
    pitch: i32,
    top: i32,
    ascent: i32,
    /// Where code's glyph box starts (its baseline on the line's).
    mono_top: i32,
}

impl Fonts {
    /// `face`: the face for the text's script ([`text::script_face`]), else the interface face.
    fn new(dpi: u32, face: Option<&'static str>) -> Option<Fonts> {
        let sized = |weight: i32| match face {
            Some(f) => Font(text::font(f, win::scale(FONT_DIP, dpi), weight)),
            None => Font::ui(FONT_DIP, weight, dpi),
        };
        let (ui, semi, mono) = (sized(400), sized(600), Font::mono(CODE_DIP, dpi));
        let d = Dib::new(1, 1)?;
        let (h, ascent) = {
            let _s = text::Select::font(d.dc, ui.0);
            (text::line_height(d.dc), text::ascent(d.dc))
        };
        let mono_ascent = {
            let _s = text::Select::font(d.dc, mono.0);
            text::ascent(d.dc)
        };
        let pitch = win::scale(LINE_DIP, dpi).max(h);
        let top = (pitch - h) / 2;
        Some(Fonts { dpi, face, ui, semi, mono, pitch, top, ascent, mono_top: top + ascent - mono_ascent })
    }

    fn of(&self, s: Sty) -> &Font {
        match s {
            Sty::Plain => &self.ui,
            Sty::Bold => &self.semi,
            Sty::Code => &self.mono,
        }
    }
}

/// "Open chat" under a cut text: its words and where it sits (window pixels).
#[derive(Clone, Debug)]
struct Link {
    label: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Link {
    fn contains(&self, x: i32, y: i32) -> bool {
        let slop = self.h / 4;
        x >= self.x - slop && x < self.x + self.w + slop && y >= self.y && y < self.y + self.h
    }
}

struct Layout {
    theme: Theme,
    rich: Rich,
    rtl: bool,
    lines: Vec<Line>,
    /// The text box's top-left in the window and its width.
    origin: (i32, i32),
    text_w: i32,
    link: Option<Link>,
    /// Reading time once typed.
    read_ms: f64,
    /// Window rect on screen (content plus shadow margin).
    win: Rect,
    /// The bubble body inside the window.
    body: RectF,
    /// Where the level bars go (listening only).
    bars: Option<RectF>,
    radius: f32,
    /// The tail pointing at Foxy: base centre, outward direction, half width, length.
    tail: ((f32, f32), (f32, f32), f32, f32),
    /// The tail's tip: the bubble grows from it and shrinks into it.
    pivot: (f32, f32),
    /// Shadow, border, body and tail: painted once per layout, so a typing frame only draws text.
    base: Option<Vec<u32>>,
    /// The last composed frame at full size, and what it shows (characters typed, link hovered, bars frame).
    frame: Vec<u32>,
    frame_key: Option<(usize, bool, u32)>,
    /// What the window shows now (frame, scale ‰, opacity), so a tick that changes none of it draws nothing.
    shown: Option<((usize, bool, u32), i32, u8)>,
}

impl Layout {
    fn total(&self) -> usize {
        self.rich.chars.len()
    }
}

/// Lay out `rich` for Foxy at `a`. Pure apart from measuring text.
fn make_layout(rich: Rich, mode: Mode, a: &Anchor, fonts: &Fonts, theme: Theme) -> Option<Layout> {
    let px = |d: f64| win::scale(d, a.dpi);
    let pad = (px(PAD_DIP.0), px(PAD_DIP.1));
    let chip = px(CHIP_PAD_DIP);
    let all: String = rich.chars.iter().collect();
    let rtl = text::reads_rtl(&all);
    let meter = if mode == Mode::Listening { px(8.0) + px(20.0) } else { 0 };
    let max_text = px(MAX_W_DIP) - 2 * pad.0 - meter;
    let d = Dib::new(1, 1)?;
    // Width of characters a..b: each style run in its font, code with room for its chip. Right-to-left text is
    // measured (and drawn) whole, in the plain face.
    let measure = |r: &Rich, a: usize, b: usize| -> i32 {
        if rtl {
            let _s = text::Select::font(d.dc, fonts.ui.0);
            return text::width(d.dc, &r.string(a, b));
        }
        let mut w = 0;
        let mut i = a;
        while i < b {
            let s = r.sty[i];
            let j = (i..b).find(|&k| r.sty[k] != s).unwrap_or(b);
            let _s = text::Select::font(d.dc, fonts.of(s).0);
            w += text::width(d.dc, &r.string(i, j)) + if s == Sty::Code { 2 * chip } else { 0 };
            i = j;
        }
        w
    };
    let mut ranges = text::wrap_ranges(&rich.chars, max_text, |a, b| measure(&rich, a, b));
    let (kept, cut) = if mode == Mode::Words { keep_lines(ranges.len()) } else { (ranges.len(), false) };
    ranges.truncate(kept);
    let mut rich = rich;
    if cut && let Some(last) = ranges.last_mut() {
        let ell_w = {
            let _s = text::Select::font(d.dc, fonts.ui.0);
            text::width(d.dc, "…")
        };
        let n = cut_for_ellipsis(&rich.chars, last.0, last.1, max_text, ell_w, |a, b| measure(&rich, a, b));
        rich.chars.truncate(last.0 + n);
        rich.sty.truncate(last.0 + n);
        rich.push('…', Sty::Plain);
        last.1 = n + 1;
    }
    let mut lines: Vec<Line> = ranges
        .iter()
        .map(|&(start, len)| {
            let mut runs = Vec::new();
            let mut x = 0;
            if !rtl {
                let mut i = start;
                while i < start + len {
                    let s = rich.sty[i];
                    let j = (i..start + len).find(|&k| rich.sty[k] != s).unwrap_or(start + len);
                    let _s = text::Select::font(d.dc, fonts.of(s).0);
                    let w = text::width(d.dc, &rich.string(i, j));
                    let inset = if s == Sty::Code { chip } else { 0 };
                    runs.push(Run { start: i, end: j, sty: s, x: x + inset, w });
                    x += w + 2 * inset;
                    i = j;
                }
            } else {
                x = measure(&rich, start, start + len);
            }
            Line { start, len, x: 0, w: x, runs }
        })
        .collect();
    let label = cut.then(|| i18n::t(Msg::OpenChat).to_string());
    let link_w = label.as_ref().map_or(0, |l| {
        let _s = text::Select::font(d.dc, fonts.semi.0);
        text::width(d.dc, l)
    });
    let text_w = lines.iter().map(|l| l.w).max().unwrap_or(0).max(link_w);
    if rtl {
        for l in &mut lines {
            l.x = text_w - l.w;
        }
    }
    let link_gap = px(2.0);
    let text_h = fonts.pitch * lines.len().max(1) as i32 + if label.is_some() { link_gap + fonts.pitch } else { 0 };
    let (bw, bh) = ((text_w + meter + 2 * pad.0).max(px(40.0)), text_h + 2 * pad.1);
    let m = px(MARGIN_DIP);
    let (x, y) = place_near(a, bw, bh);
    let body = RectF::new(m as f32, m as f32, bw as f32, bh as f32);
    let radius = px(RADIUS_DIP) as f32;
    // The tail sits on the side facing Foxy, aimed at his head where the body's straight edge allows.
    let along = |lo: f32, len: f32, want: f32| {
        let (min, max) = (lo + radius + px(3.0) as f32, lo + len - radius - px(3.0) as f32);
        if min > max { lo + len / 2.0 } else { want.clamp(min, max) }
    };
    let head = ((a.pose.x + a.pose.w / 2 - (x - m)) as f32, (a.pose.y + a.pose.h / 5 - (y - m)) as f32);
    let (base, dir) = match a.edge {
        Edge::Right => ((body.x + body.w, along(body.y, body.h, head.1)), (1.0, 0.0)),
        Edge::Left => ((body.x, along(body.y, body.h, head.1)), (-1.0, 0.0)),
        Edge::Bottom => ((along(body.x, body.w, head.0), body.y + body.h), (0.0, 1.0)),
        Edge::Top => ((along(body.x, body.w, head.0), body.y), (0.0, -1.0)),
    };
    let (hw, len) = (px(TAIL_DIP.0) as f32, px(TAIL_DIP.1) as f32);
    // Text box: after the bars when they lead (right to left), else at the padding.
    let origin = (m + pad.0 + if rtl { meter } else { 0 }, m + pad.1);
    let bars = (meter > 0).then(|| {
        let line = (fonts.pitch as f32).min(px(20.0) as f32);
        let bx = if rtl { body.x + pad.0 as f32 } else { body.x + (bw - pad.0 - px(20.0)) as f32 };
        RectF::new(bx, body.y + (bh as f32 - line) / 2.0, px(20.0) as f32, line)
    });
    let link = label.map(|label| {
        let y = origin.1 + fonts.pitch * lines.len() as i32 + link_gap;
        let x = if rtl { origin.0 + text_w - link_w } else { origin.0 };
        Link { label, x, y, w: link_w, h: fonts.pitch }
    });
    let read = read_ms(words(&rich.chars), link.is_some());
    Some(Layout {
        theme,
        rtl,
        lines,
        origin,
        text_w,
        link,
        read_ms: read,
        win: Rect::new(x - m, y - m, bw + 2 * m, bh + 2 * m),
        body,
        bars,
        radius,
        tail: (base, dir, hw, len),
        pivot: (base.0 + dir.0 * len, base.1 + dir.1 * len),
        base: None,
        frame: Vec::new(),
        frame_key: None,
        shown: None,
        rich,
    })
}

/// Draw the bubble with `typed` characters (and the link once all are typed, underlined when `hover`) into `dib`.
fn compose(dib: &mut Dib, l: &mut Layout, f: &Fonts, typed: usize, hover: bool, level: f32, frame: u32) {
    let (w, h) = (l.win.w, l.win.h);
    let t = l.theme;
    let base = l.base.get_or_insert_with(|| paint_base(w, h, l.body, l.radius, l.tail, t, f.dpi));
    let px = dib.px();
    px.copy_from_slice(base);
    let (ox, oy) = l.origin;
    // Code chips first, under their text (a chip shows once its first character is typed).
    let chip_bg = theme::mix(t.surface, t.border, if t.dark { 0.75 } else { 0.55 });
    let chip = win::scale(CHIP_PAD_DIP, f.dpi);
    for (i, line) in l.lines.iter().enumerate() {
        let y = oy + i as i32 * f.pitch;
        for r in line.runs.iter().filter(|r| r.sty == Sty::Code && r.start < typed) {
            let rf = RectF::new((ox + line.x + r.x - chip) as f32, (y + 1) as f32, (r.w + 2 * chip) as f32, (f.pitch - 2) as f32);
            gfx::fill_round_rect(px, w, h, rf, chip as f32 + 1.0, chip_bg, 1.0);
        }
    }
    for (i, line) in l.lines.iter().enumerate() {
        let y = oy + i as i32 * f.pitch;
        let end = (line.start + line.len).min(typed);
        if end <= line.start {
            break;
        }
        if l.rtl {
            let s = l.rich.string(line.start, end);
            // Right-aligned in the text box (a little slack on the left, so rounding never ellipsises it).
            let rc = RECT { left: ox - 8, top: y, right: ox + l.text_w, bottom: y + f.pitch };
            text::draw_line(dib.dc, f.ui.0, &s, rc, t.text, DT_RIGHT | DT_RTLREADING);
            continue;
        }
        for r in &line.runs {
            let e = r.end.min(end);
            if e <= r.start {
                break;
            }
            let top = if r.sty == Sty::Code { f.mono_top } else { f.top };
            text::draw_run(dib.dc, f.of(r.sty).0, &l.rich.string(r.start, e), ox + line.x + r.x, y + top, f.pitch, t.text);
        }
    }
    let link_color = if t.dark { ACCENT } else { ACCENT_PRESSED };
    let link = l.link.as_ref().filter(|_| typed >= l.total());
    if let Some(k) = link {
        let rc = RECT { left: k.x - 8, top: k.y, right: k.x + k.w + 8, bottom: k.y + k.h };
        let align = if l.rtl { DT_RIGHT | DT_RTLREADING } else { DT_LEFT };
        let rc = if l.rtl { RECT { left: rc.left, right: k.x + k.w, ..rc } } else { RECT { left: k.x, ..rc } };
        text::draw_line(dib.dc, f.semi.0, &k.label, rc, link_color, align);
    }
    let px = dib.px();
    gfx::restore_alpha(px, l.base.as_deref().unwrap_or_default());
    if let (Some(k), true) = (link, hover) {
        let y = k.y + (k.h - (f.pitch - 2 * f.top)) / 2 + f.ascent + win::scale(2.0, f.dpi);
        gfx::fill_rect(px, w, h, k.x, y, k.w, win::scale(1.0, f.dpi).max(1), link_color);
    }
    if let Some(bars) = l.bars {
        paint_bars(px, w, h, bars, level, frame, if t.dark { ACCENT } else { ACCENT_PRESSED });
    }
}

/// A fade in progress.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fade {
    None,
    In(Instant),
    Out(Instant, Then),
}

/// What happens once the bubble has faded out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    /// It is done: forget the words.
    Clear,
    /// Foxy moves (or the card is up): keep the words and come back after.
    Keep,
}

struct Bubble {
    hwnd: HWND,
    /// The language the fonts were made for (it picks the face).
    font_lang: i18n::Lang,
    fonts: Option<Fonts>,
    /// What to show ("" once it is done, even while it still fades out).
    text: String,
    /// A click anywhere opens the chat; it stays until clicked (or replaced).
    reach: bool,
    anchor: Option<Anchor>,
    /// The lane the current layout was placed for.
    placed_for: Option<(Edge, Rect)>,
    layout: Option<Layout>,
    dib: Option<Dib>,
    /// The window's pixels are not the composed frame (scaled, or cleared on hiding).
    dib_stale: bool,
    /// When typing started (None until first shown).
    typing_since: Option<Instant>,
    typed: usize,
    /// When it fades out by itself (words only).
    deadline: Option<Instant>,
    fade: Fade,
    /// The window is on screen (also while it fades out).
    visible: bool,
    /// When it went away with its words kept (its timers pause meanwhile).
    hidden_at: Option<Instant>,
    /// Hidden while the approval card is up.
    suppressed: bool,
    mode: Mode,
    /// The bars' height share, 0..1, eased towards the live level.
    level: f32,
    /// Takes clicks now (not WS_EX_TRANSPARENT).
    clickable: bool,
    /// The pointer is over the window / over "Open chat"; the button went down on the bubble.
    mouse_in: bool,
    hover: bool,
    pressed: bool,
}

thread_local! {
    static STATE: RefCell<Option<Bubble>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Bubble) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn dur(ms: f64) -> Duration {
    Duration::from_secs_f64(ms.max(0.0) / 1000.0)
}

pub fn init() -> anyhow::Result<()> {
    let cls = ui::register_class("FoxyFaceBubble", Some(bubble_proc));
    let hwnd = ui::create(
        &cls,
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
        WS_POPUP,
    )?;
    win::exclude_from_capture(hwnd);
    win::dwm_plain(hwnd);
    crate::guard::register(hwnd, "speech bubble", crate::guard::Kind::Layered, || with(|b| b.visible), || {
        with(|b| b.vanish(Then::Clear));
    });
    STATE.with(|s| {
        *s.borrow_mut() = Some(Bubble {
            hwnd,
            font_lang: i18n::Lang::Auto,
            fonts: None,
            text: String::new(),
            reach: false,
            anchor: None,
            placed_for: None,
            layout: None,
            dib: None,
            dib_stale: true,
            typing_since: None,
            typed: 0,
            deadline: None,
            fade: Fade::None,
            visible: false,
            hidden_at: None,
            suppressed: false,
            mode: Mode::Words,
            level: 0.0,
            clickable: false,
            mouse_in: false,
            hover: false,
            pressed: false,
        })
    });
    Ok(())
}

pub fn destroy() {
    if let Some(hwnd) = with(|b| b.hwnd) {
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Show `text` (typed out) next to Foxy; "" hides the bubble. It fades out by itself once read.
pub fn say(text: &str) {
    say_with(text, false);
}

/// [`say`]; with `click_opens_chat`, a click anywhere on the bubble opens the full chat, and the bubble stays
/// until then (or until replaced; 20 s at most).
pub fn say_with(text: &str, click_opens_chat: bool) {
    show(text, Mode::Words, click_opens_chat);
}

/// The user is talking to Foxy: "Listening…" with live level bars.
pub fn listening() {
    show(i18n::t(Msg::Listening), Mode::Listening, false);
}

/// The take is being turned into text.
pub fn transcribing() {
    // What the bubble says while a take is being turned into text.
    show(i18n::t(Msg::OneMoment), Mode::Transcribing, false);
}

/// The bubble shows a take ("Listening…" or the wait after it).
pub fn in_voice() -> bool {
    with(|b| b.mode != Mode::Words && !b.text.is_empty()).unwrap_or(false)
}

/// The take is over. Clears "Listening…" (or the wait after it) unless Foxy already said something else.
/// Returns true when it did.
pub fn end_voice() -> bool {
    let voice = in_voice();
    if voice {
        say("");
    }
    voice
}

fn show(text: &str, mode: Mode, reach: bool) {
    with(|b| {
        let text = text.trim();
        if b.mode == mode && mode != Mode::Words && b.text == text {
            return; // already showing it
        }
        b.mode = mode;
        b.level = 0.0;
        if text.is_empty() {
            b.hide(Then::Clear);
            return;
        }
        let fading_out = matches!(b.fade, Fade::Out(..));
        if mode == Mode::Words && b.visible && !fading_out && b.text == text && b.reach == reach {
            // Said again: no retyping, just more time.
            b.deadline = b.deadline.zip(b.layout.as_ref()).map(|(d, l)| d.max(Instant::now() + dur(l.read_ms)));
            return;
        }
        b.text = text.to_string();
        b.reach = reach && mode == Mode::Words;
        b.typing_since = None;
        b.typed = 0;
        b.deadline = None;
        b.hidden_at = None;
        b.layout = None;
        b.placed_for = None;
        b.hover = false;
        b.update();
    });
    ui::wake();
}

/// Foxy moved (None while moving or away).
pub fn set_anchor(a: Option<Anchor>) {
    with(|b| {
        b.anchor = a;
        match a {
            None => b.hide(Then::Keep),
            Some(a) if b.placed_for != Some((a.edge, a.lane)) => {
                if !b.text.is_empty() {
                    b.layout = None;
                }
                b.update();
            }
            Some(_) => b.update(),
        }
    });
    ui::wake();
}

/// Hide while the approval card is up.
pub fn set_suppressed(on: bool) {
    with(|b| {
        b.suppressed = on;
        if on { b.hide(Then::Keep) } else { b.update() }
    });
    ui::wake();
}

/// Advance typing and fading. Returns true while either is running.
pub fn tick(now: Instant) -> bool {
    with(|b| b.tick(now)).unwrap_or(false)
}

/// Top-left of a `w`×`h` box on the screen-centre side of Foxy, clamped to the work area.
pub fn place_near(a: &Anchor, w: i32, h: i32) -> (i32, i32) {
    let gap = win::scale(10.0, a.dpi);
    let margin = win::scale(6.0, a.dpi);
    let p = &a.pose;
    let (x, y) = match a.edge {
        Edge::Right => (p.x - w - gap, p.y + p.h / 10),
        Edge::Left => (p.x + p.w + gap, p.y + p.h / 10),
        Edge::Bottom => (p.x + p.w / 2 - w / 2, p.y - h - gap),
        Edge::Top => (p.x + p.w / 2 - w / 2, p.y + p.h + gap),
    };
    let wa = &a.work;
    let cx = x.clamp(wa.x + margin, (wa.x + wa.w - w - margin).max(wa.x + margin));
    let cy = y.clamp(wa.y + margin, (wa.y + wa.h - h - margin).max(wa.y + margin));
    (cx, cy)
}

impl Bubble {
    /// Fade out (and then forget the words, or keep them for later).
    fn hide(&mut self, then: Then) {
        if then == Then::Clear {
            // Done now, even while it still fades: nothing brings these words back.
            self.text.clear();
            self.reach = false;
            self.deadline = None;
        }
        if !self.visible {
            match then {
                Then::Clear => self.forget(),
                Then::Keep if self.hidden_at.is_none() && self.typing_since.is_some() => self.hidden_at = Some(Instant::now()),
                Then::Keep => {}
            }
            return;
        }
        let now = Instant::now();
        self.fade = match self.fade {
            Fade::Out(t0, Then::Keep) => Fade::Out(t0, then),
            Fade::Out(t0, Then::Clear) => Fade::Out(t0, Then::Clear),
            // Half faded in: fade out from about where it got to.
            Fade::In(t0) => Fade::Out(now - dur(OUT_MS * (1.0 - (ms(now - t0) / IN_MS).clamp(0.0, 1.0))), then),
            Fade::None => Fade::Out(now, then),
        };
        self.set_clickable(false);
        ui::wake();
    }

    /// Off the screen now, leaving nothing behind (an empty frame first, then hidden).
    fn vanish(&mut self, then: Then) {
        if self.visible {
            self.set_clickable(false);
            if let (Some(d), Some(l)) = (self.dib.as_mut(), self.layout.as_mut()) {
                d.px().fill(0);
                let _ = d.present(self.hwnd, l.win.x, l.win.y, 0);
                l.shown = None;
                self.dib_stale = true;
            }
            // SAFETY: our own window and timer.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), HOLD_TIMER);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
        self.fade = Fade::None;
        self.mouse_in = false;
        self.hover = false;
        self.pressed = false;
        if then == Then::Clear || self.text.is_empty() {
            self.text.clear();
            self.forget();
        } else if self.typing_since.is_some() {
            self.hidden_at = Some(Instant::now());
        }
    }

    /// Nothing to say any more.
    fn forget(&mut self) {
        self.reach = false;
        self.layout = None;
        self.placed_for = None;
        self.typing_since = None;
        self.typed = 0;
        self.deadline = None;
        self.hidden_at = None;
        if self.mode != Mode::Words && self.text.is_empty() {
            self.mode = Mode::Words;
        }
    }

    /// Show (or re-place) the bubble if there are words, a settled Foxy, and no card.
    fn update(&mut self) {
        if self.text.is_empty() {
            return; // nothing to show (a fade-out may still run)
        }
        let Some(anchor) = self.anchor else {
            self.hide(Then::Keep);
            return;
        };
        if self.suppressed {
            self.hide(Then::Keep);
            return;
        }
        let now = Instant::now();
        if let Fade::Out(t0, _) = self.fade {
            // Back before it was gone: fade in again from about where the fade-out got to.
            let p = (ms(now - t0) / OUT_MS).clamp(0.0, 1.0);
            self.fade = Fade::In(now - dur(IN_MS * (1.0 - p)));
        }
        if self.layout.is_none() {
            self.ensure_fonts(anchor.dpi, text::script_face(&self.text));
            let fonts = self.fonts.as_ref();
            let rich = if self.mode == Mode::Words { rich(&self.text) } else { Rich::plain(&self.text) };
            self.layout = fonts.and_then(|f| make_layout(rich, self.mode, &anchor, f, theme::bubble(theme::current())));
            self.placed_for = Some((anchor.edge, anchor.lane));
        }
        let Some(l) = self.layout.as_ref() else { return };
        if let Some(h) = self.hidden_at.take() {
            // Its timers pause while it is away.
            let away = now - h;
            self.typing_since = self.typing_since.map(|t| t + away);
            self.deadline = self.deadline.map(|d| d + away);
        }
        let t0 = *self.typing_since.get_or_insert(now);
        if self.deadline.is_none() && self.mode == Mode::Words {
            let stay = if self.reach { REACH_MS } else { typing_ms(l.total()) + l.read_ms };
            self.deadline = Some(t0 + dur(stay));
        }
        let first = !self.visible;
        if first {
            self.fade = Fade::In(now);
        }
        self.render(now);
        if first && self.layout.is_some() {
            // SAFETY: our own window; top-most without activation; a timer on it while it shows.
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE);
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                SetTimer(Some(self.hwnd), HOLD_TIMER, HOLD_MS, None);
            }
            self.visible = true;
        }
        self.refresh_clicks();
    }

    fn ensure_fonts(&mut self, dpi: u32, face: Option<&'static str>) {
        if self.fonts.as_ref().is_none_or(|f| f.dpi != dpi || f.face != face) || self.font_lang != win::font_key() {
            self.font_lang = win::font_key();
            self.fonts = Fonts::new(dpi, face);
        }
    }

    fn render(&mut self, now: Instant) {
        let started = Instant::now();
        let (opacity, scale) = match self.fade {
            Fade::In(t0) => fade_in(ms(now.saturating_duration_since(t0))),
            Fade::Out(t0, _) => fade_out(ms(now.saturating_duration_since(t0))),
            Fade::None => (1.0, 1.0),
        };
        let alpha = (opacity * 255.0).round() as u8;
        let (Some(l), Some(fonts)) = (self.layout.as_mut(), self.fonts.as_ref()) else { return };
        let total = l.total();
        let typed = match self.typing_since {
            Some(_) if self.mode != Mode::Words => total,
            Some(t0) => typed(total, ms(now.saturating_duration_since(t0))),
            None => total,
        };
        self.typed = typed;
        // The bars move a few times a second, so a listening bubble costs little.
        let frame = match (l.bars, self.typing_since) {
            (Some(_), Some(t0)) => (now.saturating_duration_since(t0).as_millis() * BAR_FPS / 1000) as u32,
            _ => 0,
        };
        if self.dib.as_ref().is_none_or(|d| d.w != l.win.w || d.h != l.win.h) {
            self.dib = Dib::new(l.win.w, l.win.h);
            l.frame_key = None;
            l.shown = None;
        }
        let Some(dib) = self.dib.as_mut() else {
            crate::guard::presented(self.hwnd, false);
            return;
        };
        let key = (typed, self.hover, frame);
        let permille = (scale * 1000.0).round() as i32;
        if l.shown == Some((key, permille, alpha)) && !self.dib_stale {
            return;
        }
        let mut fresh = false;
        if l.frame_key != Some(key) || l.frame.len() != (l.win.w * l.win.h) as usize {
            if l.bars.is_some() {
                self.level += (crate::popup::level_share() - self.level) * 0.45;
            }
            compose(dib, l, fonts, typed, self.hover, self.level, frame);
            l.frame.clear();
            l.frame.extend_from_slice(dib.px());
            l.frame_key = Some(key);
            fresh = true;
        }
        if permille != 1000 {
            gfx::scale_about(dib.px(), &l.frame, l.win.w, l.win.h, scale as f32, l.pivot);
            self.dib_stale = true;
        } else if !fresh && self.dib_stale {
            dib.px().copy_from_slice(&l.frame);
            self.dib_stale = false;
        } else if fresh {
            self.dib_stale = false;
        }
        let ok = dib.present(self.hwnd, l.win.x, l.win.y, alpha);
        if matches!(self.fade, Fade::Out(..)) {
            // Fading out on purpose: not an empty window.
            crate::guard::presented(self.hwnd, ok);
        } else {
            crate::guard::presented_at(self.hwnd, ok, alpha);
        }
        l.shown = Some((key, permille, alpha));
        crate::perf::frame("bubble", started);
    }

    fn tick(&mut self, now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        if let Fade::Out(t0, then) = self.fade
            && ms(now.saturating_duration_since(t0)) >= OUT_MS
        {
            self.vanish(then);
            return false;
        }
        self.expire(now);
        self.render(now);
        if let Fade::In(t0) = self.fade
            && ms(now.saturating_duration_since(t0)) >= IN_MS
        {
            self.fade = Fade::None;
        }
        self.refresh_clicks();
        let typing = self.layout.as_ref().is_some_and(|l| self.typed < l.total());
        typing || self.fade != Fade::None || self.mode == Mode::Listening
    }

    /// The hold timer: the click policy and the reading time. Returns true when a fade-out started.
    fn hold(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        let before = self.fade;
        self.expire(Instant::now());
        self.refresh_clicks();
        self.fade != before
    }

    /// Read: fade out (not while the pointer rests on it or a click is under way).
    fn expire(&mut self, now: Instant) {
        if self.mode != Mode::Words || self.text.is_empty() || matches!(self.fade, Fade::Out(..)) {
            return;
        }
        let Some(d) = self.deadline else { return };
        if self.mouse_in || self.pressed {
            self.deadline = Some(d.max(now + HOVER_KEEP));
        } else if now >= d {
            self.hide(Then::Clear);
        }
    }

    /// Take clicks only while Foxy's own clicks can never land on the bubble.
    fn refresh_clicks(&mut self) {
        let want = self.visible
            && self.mode == Mode::Words
            && !self.text.is_empty()
            && !matches!(self.fade, Fade::Out(..))
            && self.layout.as_ref().is_some_and(|l| {
                let margin = self.fonts.as_ref().map_or(32, |f| win::scale(CLICK_MARGIN_DIP, f.dpi));
                crate::hit::may_take_clicks(l.win, margin)
            });
        self.set_clickable(want);
    }

    /// Click-through or not (only while on screen; WS_EX_LAYERED itself never changes).
    fn set_clickable(&mut self, on: bool) {
        if on == self.clickable || !self.visible {
            return;
        }
        // SAFETY: our own window; only WS_EX_TRANSPARENT changes.
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let t = WS_EX_TRANSPARENT.0 as isize;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, if on { ex & !t } else { ex | t });
        }
        self.clickable = on;
        if !on {
            self.mouse_in = false;
            self.hover = false;
            self.pressed = false;
        }
    }

    /// "Open chat" is shown and under window point (x, y).
    fn over_link(&self, x: i32, y: i32) -> bool {
        self.layout.as_ref().is_some_and(|l| self.typed >= l.total() && l.link.as_ref().is_some_and(|k| k.contains(x, y)))
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        if !self.mouse_in {
            self.mouse_in = true;
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            // SAFETY: a valid struct for our own window.
            let _ = unsafe { TrackMouseEvent(&mut tme) };
        }
        let hover = self.over_link(x, y);
        if hover != self.hover {
            self.hover = hover;
            self.render(Instant::now());
        }
    }

    fn mouse_leave(&mut self) {
        self.mouse_in = false;
        self.pressed = false;
        if self.hover {
            self.hover = false;
            self.render(Instant::now());
        }
    }

    /// A click at window point (x, y): the bubble goes. Returns true when it should open the chat.
    fn click(&mut self, x: i32, y: i32) -> bool {
        if !std::mem::take(&mut self.pressed) || !self.visible || matches!(self.fade, Fade::Out(..)) {
            return false;
        }
        let open = self.reach || self.over_link(x, y);
        self.hide(Then::Clear);
        open
    }

    /// The hand over what opens the chat.
    fn hand_at(&self, x: i32, y: i32) -> bool {
        self.clickable && (self.reach || self.over_link(x, y))
    }

    /// Window point of the pointer.
    fn pointer(&self) -> (i32, i32) {
        let (x, y) = win::cursor_pos();
        self.layout.as_ref().map_or((x, y), |l| (x - l.win.x, y - l.win.y))
    }
}

/// Pure: the height share (0..1) of bar `i` for a level share and an animation frame. Silence keeps a low
/// resting row; speech lifts the middle bars most, with a little movement so it reads as live.
fn bar_height(i: usize, level: f32, frame: u32) -> f32 {
    let wobble = 0.8 + 0.2 * ((frame as f32 * 0.9 + i as f32 * 1.7).sin());
    (0.22 + 0.78 * level.clamp(0.0, 1.0) * BAR_SHAPE[i % BAR_SHAPE.len()] * wobble).clamp(0.22, 1.0)
}

/// The level bars in `r`, centred vertically, rounded.
#[allow(clippy::too_many_arguments)]
fn paint_bars(px: &mut [u32], w: i32, h: i32, r: RectF, level: f32, frame: u32, color: u32) {
    let n = BAR_SHAPE.len();
    let gap = r.w / (n as f32 * 2.2);
    let bw = (r.w - gap * (n as f32 - 1.0)) / n as f32;
    for i in 0..n {
        let bh = (r.h * bar_height(i, level, frame)).max(bw);
        let bar = RectF::new(r.x + i as f32 * (bw + gap), r.y + (r.h - bh) / 2.0, bw, bh);
        gfx::fill_round_rect(px, w, h, bar, bw / 2.0, color, 1.0);
    }
}

/// The bubble without its text: a soft two-layer shadow, the hairline border, the body and the tail.
#[allow(clippy::type_complexity)]
fn paint_base(w: i32, h: i32, body: RectF, radius: f32, tail: ((f32, f32), (f32, f32), f32, f32), t: Theme, dpi: u32) -> Vec<u32> {
    let px = |d: f64| win::scale(d, dpi) as f32;
    let mut buf = vec![0u32; (w.max(1) * h.max(1)) as usize];
    // A tight contact shadow and a wide soft one; stronger in dark mode, where the desktop is dark too.
    let (near, far) = if t.dark { (0.30, 0.38) } else { (0.07, 0.13) };
    gfx::shadow(&mut buf, w, h, body, radius, px(1.0), px(2.0), 0x000000, near);
    gfx::shadow(&mut buf, w, h, body, radius, px(4.0), px(14.0), 0x000000, far);
    let ((bx, by), (dx, dy), hw, len) = tail;
    let tri = |inset: f32| {
        // Base pushed into the body, tip pulled back by the border width.
        let (cx, cy) = (bx - dx * 2.0, by - dy * 2.0);
        let (tx, ty) = (-dy, dx);
        let k = hw - inset;
        vec![(cx + tx * k, cy + ty * k), (bx + dx * (len - inset * 1.4), by + dy * (len - inset * 1.4)), (cx - tx * k, cy - ty * k)]
    };
    gfx::fill_round_rect(&mut buf, w, h, body, radius, t.border, 1.0);
    gfx::fill_polygon(&mut buf, w, h, &tri(0.0), t.border, 1.0);
    let inner = RectF::new(body.x + 1.0, body.y + 1.0, body.w - 2.0, body.h - 2.0);
    gfx::fill_round_rect(&mut buf, w, h, inner, radius - 1.0, t.surface, 1.0);
    gfx::fill_polygon(&mut buf, w, h, &tri(1.0), t.surface, 1.0);
    buf
}

/// Window point of a mouse message.
fn point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn bubble_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let on = with(|b| b.clickable && b.visible && !matches!(b.fade, Fade::Out(..))).unwrap_or(false);
            LRESULT(if on { HTCLIENT as isize } else { HTTRANSPARENT as isize })
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let hand = with(|b| {
                let (x, y) = b.pointer();
                b.hand_at(x, y)
            })
            .unwrap_or(false);
            // SAFETY: system cursors.
            unsafe {
                if let Ok(c) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let (x, y) = point(lp);
            with(|b| b.mouse_move(x, y));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(Bubble::mouse_leave);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            with(|b| b.pressed = b.clickable);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = point(lp);
            // Decide with the bubble borrowed; open the chat after (it may call back into the bubble).
            if with(|b| b.click(x, y)).unwrap_or(false) {
                crate::popup::show_card();
            }
            ui::wake();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == HOLD_TIMER => {
            if with(Bubble::hold).unwrap_or(false) {
                ui::wake();
            }
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_rest_low_in_silence_and_rise_with_the_voice() {
        for f in 0..40 {
            for i in 0..BAR_SHAPE.len() {
                let quiet = bar_height(i, 0.0, f);
                let loud = bar_height(i, 1.0, f);
                assert!((0.22..=0.23).contains(&quiet), "silence rests low: {quiet}");
                assert!(loud > 0.4 && loud <= 1.0, "speech lifts every bar: {loud}");
            }
            assert!(bar_height(1, 1.0, f) > bar_height(3, 1.0, f), "the middle bars rise most");
        }
    }

    #[test]
    fn typing_is_quick_for_short_texts_and_capped_for_long_ones() {
        assert_eq!(typing_ms(10), 140.0, "14 ms a character");
        assert_eq!(typing_ms(400), TYPE_MAX_MS, "never longer than 1.2 s");
        assert_eq!(typed(10, 0.0), 1, "the first character shows at once");
        assert_eq!(typed(10, 70.0), 6);
        assert_eq!(typed(10, 10_000.0), 10);
        assert_eq!(typed(400, 600.0), 201, "long texts type faster");
        assert_eq!(typed(400, TYPE_MAX_MS), 400);
        assert_eq!(typed(0, 0.0), 0);
    }

    #[test]
    fn reading_time_follows_the_words() {
        let w = |s: &str| words(&s.chars().collect::<Vec<_>>());
        assert_eq!(w("Done."), 1.0);
        assert_eq!(w("Opening Outlook, then the Q4 thread."), 6.0);
        assert_eq!(w("— · …"), 0.0, "punctuation is not a word");
        assert_eq!(w("これはテストです"), 4.0, "two characters a word");
        assert_eq!(read_ms(1.0, false), READ_MIN_MS, "a word stays long enough to notice");
        let sentence = read_ms(12.0, false);
        assert!(sentence > READ_MIN_MS && sentence < 5000.0, "{sentence}");
        assert!(read_ms(40.0, false) > read_ms(20.0, false));
        assert_eq!(read_ms(500.0, false), READ_MAX_MS, "never forever");
        assert_eq!(read_ms(500.0, true), READ_MAX_MS + READ_LINK_MS, "time to reach the link");
    }

    #[test]
    fn fades_grow_in_and_shrink_out() {
        assert_eq!(fade_in(0.0), (0.0, IN_SCALE));
        assert_eq!(fade_in(IN_MS), (1.0, 1.0));
        let (o, s) = fade_in(IN_MS / 2.0);
        assert!(o > 0.5 && s > 0.98, "ease-out: most of it early ({o}, {s})");
        assert_eq!(fade_out(0.0), (1.0, 1.0));
        assert_eq!(fade_out(OUT_MS), (0.0, OUT_SCALE));
        let (o, _) = fade_out(OUT_MS / 2.0);
        assert!(o > 0.5, "ease-in: it lingers, then goes ({o})");
    }

    #[test]
    fn long_texts_are_cut_with_a_link() {
        assert_eq!(keep_lines(1), (1, false));
        assert_eq!(keep_lines(MAX_LINES), (MAX_LINES, false), "five lines still fit");
        assert_eq!(keep_lines(MAX_LINES + 1), (MAX_LINES - 1, true), "four lines and the link");
        assert_eq!(keep_lines(40), (MAX_LINES - 1, true));
        // 10 px a character, 100 px wide, "…" 10 px.
        let chars: Vec<char> = "the quick brown fox".chars().collect();
        let w = |a: usize, b: usize| (b - a) as i32 * 10;
        assert_eq!(cut_for_ellipsis(&chars, 0, 19, 100, 10, w), 9, "back to a space: \"the quick…\"");
        let chars: Vec<char> = "ok, then more".chars().collect();
        assert_eq!(cut_for_ellipsis(&chars, 0, 13, 50, 10, w), 2, "no comma before \"…\"");
        let chars: Vec<char> = "これはとても長い文です".chars().collect();
        assert_eq!(cut_for_ellipsis(&chars, 0, 11, 60, 10, w), 5, "no spaces: cut between characters");
    }

    #[test]
    fn markdown_becomes_bold_and_code_runs() {
        let r = rich("Run **dir** then `cls`, see [the docs](https://example.com).\n\n\n## Next\n- one");
        let s: String = r.chars.iter().collect();
        assert_eq!(s, "Run dir then cls, see the docs.\nNext\n• one", "links as text, no blank lines");
        let at = |k: usize| r.sty[k];
        assert_eq!((at(0), at(4), at(6), at(7)), (Sty::Plain, Sty::Bold, Sty::Bold, Sty::Plain));
        assert_eq!((at(13), at(15), at(16)), (Sty::Code, Sty::Code, Sty::Plain));
        assert_eq!(at(s.chars().position(|c| c == 'N').unwrap()), Sty::Bold, "headings are bold");
        let r = rich("**use `ls`** now\n```\nGet-Date\n```");
        let s: String = r.chars.iter().collect();
        assert_eq!(s, "use ls now\nGet-Date");
        assert_eq!((r.sty[0], r.sty[4], r.sty[8]), (Sty::Bold, Sty::Code, Sty::Plain), "code wins over bold");
        assert!(r.sty[11..].iter().all(|&s| s == Sty::Code), "a code block shows as code");
        assert_eq!(rich("plain *soft* text").chars.iter().collect::<String>(), "plain soft text");
    }

    #[test]
    fn right_to_left_text_is_detected() {
        assert!(text::reads_rtl("مرحبا، أنا فوكسي."));
        assert!(!text::reads_rtl("Hello, I'm Foxy."));
        assert!(!text::reads_rtl("こんにちは"));
    }

    /// Renders the bubble offscreen, every edge, both themes, 100/150/200 %, into `FOXY_BUBBLE_GALLERY` (BMPs of
    /// the bubble over a grey desktop with the fox's box outlined). Run with
    /// `cargo test -p foxy-face bubble::tests::gallery -- --ignored`.
    #[test]
    #[ignore]
    fn gallery() {
        let Ok(dir) = std::env::var("FOXY_BUBBLE_GALLERY") else { return };
        let _ = std::fs::create_dir_all(&dir);
        let texts: [(&str, &str, Mode); 8] = [
            ("word", "Done.", Mode::Words),
            ("sentence", "Opening **Outlook** and searching for the `Q4 report` now.", Mode::Words),
            ("long", "I looked through your Downloads folder and found three versions of the quarterly report. The newest one, Q4-report-final-v3.xlsx, was saved yesterday at 18:42 and is the one attached to the thread with Sarah. I'll open it, check the totals on the summary sheet against the numbers in her email, and tell you if anything looks off before sending.", Mode::Words),
            ("arabic", "حسنًا، سأفتح المتصفح وأبحث عن تقرير الربع الرابع ثم أرسله إلى الفريق.", Mode::Words),
            ("arabic-long", "وجدت ثلاث نسخ من التقرير الفصلي في مجلد التنزيلات. أحدثها تم حفظه أمس، وهو المرفق في المحادثة مع سارة. سأفتحه وأتحقق من المجاميع في ورقة الملخص مقارنةً بالأرقام في رسالتها، وسأخبرك إذا بدا أي شيء غير صحيح قبل الإرسال، ثم أرسله إلى الفريق كله مع ملاحظة قصيرة تشرح ما تغير منذ النسخة السابقة.", Mode::Words),
            ("japanese", "ダウンロードフォルダで四半期レポートを三つ見つけました。最新のものを開いて、合計を確認してから送信します。問題があればお知らせします。", Mode::Words),
            ("chinese", "我在下载文件夹里找到了三个版本的季度报告，最新的是昨天保存的。我会打开它，核对汇总表上的数字，然后发送给团队。", Mode::Words),
            ("listening", "Listening…", Mode::Listening),
        ];
        for dpi in [96u32, 144, 192] {
            let k = dpi as f64 / 96.0;
            let s = |v: f64| (v * k).round() as i32;
            let work = Rect::new(0, 0, s(1280.0), s(800.0));
            for dark in [false, true] {
                let t = theme::bubble(if dark { theme::DARK } else { theme::LIGHT });
                for (name, src, mode) in texts {
                    if name.starts_with("arabic") {
                        i18n::set(i18n::Lang::Ar);
                    }
                    let fonts = Fonts::new(dpi, text::script_face(src)).expect("fonts");
                    for edge in Edge::ALL {
                        // Only the sentence goes round every edge; the rest sit on the right.
                        if edge != Edge::Right && name != "sentence" {
                            continue;
                        }
                        let pose = match edge {
                            Edge::Right => Rect::new(work.w - s(96.0), s(300.0), s(90.0), s(110.0)),
                            Edge::Left => Rect::new(s(6.0), s(300.0), s(90.0), s(110.0)),
                            Edge::Bottom => Rect::new(s(600.0), work.h - s(100.0), s(110.0), s(90.0)),
                            Edge::Top => Rect::new(s(600.0), s(10.0), s(110.0), s(90.0)),
                        };
                        let a = Anchor { edge, lane: pose, pose, work, dpi };
                        let r = if mode == Mode::Words { rich(src) } else { Rich::plain(src) };
                        let mut l = make_layout(r, mode, &a, &fonts, t).expect("layout");
                        let mut dib = Dib::new(l.win.w, l.win.h).expect("dib");
                        let total = l.total();
                        compose(&mut dib, &mut l, &fonts, total, false, 0.6, 3);
                        let theme_name = if dark { "dark" } else { "light" };
                        let file = format!("{dir}/{dpi}-{theme_name}-{name}-{edge:?}.bmp");
                        save(&file, dib.px(), &l, &a, dark);
                        if name == "long" && edge == Edge::Right {
                            // Mid-typing, link hovered, and mid grow-in.
                            compose(&mut dib, &mut l, &fonts, total / 2, false, 0.0, 0);
                            save(&format!("{dir}/{dpi}-{theme_name}-{name}-typing.bmp"), dib.px(), &l, &a, dark);
                            compose(&mut dib, &mut l, &fonts, total, true, 0.0, 0);
                            save(&format!("{dir}/{dpi}-{theme_name}-{name}-hover.bmp"), dib.px(), &l, &a, dark);
                            let src = dib.px().to_vec();
                            let (o, k) = fade_in(IN_MS * 0.35);
                            gfx::scale_about(dib.px(), &src, l.win.w, l.win.h, k as f32, l.pivot);
                            let faded: Vec<u32> = dib.px().iter().map(|&p| gfx::over(0, p, (o * 256.0) as u32)).collect();
                            save(&format!("{dir}/{dpi}-{theme_name}-{name}-growing.bmp"), &faded, &l, &a, dark);
                        }
                    }
                    i18n::set(i18n::Lang::En);
                }
            }
        }
    }

    /// The bubble's pixels over a plain desktop, with the fox's box outlined, as a 32-bit BMP.
    fn save(file: &str, px: &[u32], l: &Layout, a: &Anchor, dark: bool) {
        let pad = 16;
        let x0 = l.win.x.min(a.pose.x) - pad;
        let y0 = l.win.y.min(a.pose.y) - pad;
        let x1 = (l.win.x + l.win.w).max(a.pose.x + a.pose.w) + pad;
        let y1 = (l.win.y + l.win.h).max(a.pose.y + a.pose.h) + pad;
        let (w, h) = (x1 - x0, y1 - y0);
        let desk = if dark { 0x1B1B1A } else { 0x7A8691 };
        let mut out = vec![0xFF00_0000 | desk; (w * h) as usize];
        let p = &a.pose;
        gfx::stroke_round_rect(&mut out, w, h, RectF::new((p.x - x0) as f32, (p.y - y0) as f32, p.w as f32, p.h as f32), 6.0, 2.0, ACCENT, 1.0);
        for y in 0..l.win.h {
            for x in 0..l.win.w {
                let (ox, oy) = (x + l.win.x - x0, y + l.win.y - y0);
                let i = (oy * w + ox) as usize;
                out[i] = gfx::over(out[i], px[(y * l.win.w + x) as usize], 256);
            }
        }
        let mut f = Vec::with_capacity(54 + out.len() * 4);
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&((54 + out.len() * 4) as u32).to_le_bytes());
        f.extend_from_slice(&[0; 4]);
        f.extend_from_slice(&54u32.to_le_bytes());
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&w.to_le_bytes());
        f.extend_from_slice(&(-h).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&[0; 24]);
        for p in out {
            f.extend_from_slice(&(p | 0xFF00_0000).to_le_bytes());
        }
        std::fs::write(file, f).expect("write");
    }
}
