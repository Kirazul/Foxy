//! GDI text helpers: measuring, word wrapping (so typed-out text never reflows) and drawing.

use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DRAW_TEXT_FORMAT, DT_END_ELLIPSIS, DT_NOCLIP,
    DT_NOPREFIX, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, GetTextExtentExPointW, GetTextExtentPoint32W,
    GetTextFaceW, GetTextMetricsW, HDC, HFONT, OUT_TT_PRECIS, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};

use crate::win::{rgb, utf16};

/// True when `s` reads right to left: its first letter is Arabic or Hebrew (the Unicode rule for a paragraph's
/// direction), so Arabic shows correctly whatever the interface language.
pub fn is_rtl(s: &str) -> bool {
    s.chars().find(|c| c.is_alphabetic()).is_some_and(rtl_char)
}

fn rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Whether `s` is shown right to left: it starts with Arabic, or it has Arabic in it while the interface is Arabic
/// (“Foxy يحتاج…” starts with a Latin word but is an Arabic sentence).
pub fn reads_rtl(s: &str) -> bool {
    is_rtl(s) || (foxy_core::i18n::rtl() && s.chars().any(rtl_char))
}

/// DT_RTLREADING for right-to-left text (see [`reads_rtl`]).
fn direction(s: &str) -> DRAW_TEXT_FORMAT {
    if reads_rtl(s) { DT_RTLREADING } else { DRAW_TEXT_FORMAT(0) }
}

/// The Windows UI face made for the script of `s` when it is Arabic, Japanese, Chinese or Korean, so a reply in
/// that script reads in a proper face whatever the interface language (GDI's own fallback from a Latin face mixes
/// faces and sizes). None for other scripts: use the interface face.
pub fn script_face(s: &str) -> Option<&'static str> {
    use foxy_core::i18n::{self, Lang};
    use std::sync::OnceLock;
    static FACES: [OnceLock<&'static str>; 4] = [const { OnceLock::new() }; 4];
    let pick = |k: usize, faces: [&'static str; 2]| *FACES[k].get_or_init(|| faces.into_iter().find(|f| face_exists(f)).unwrap_or("Segoe UI"));
    let has = |f: fn(u32) -> bool| s.chars().any(|c| f(c as u32));
    let kana = |c: u32| matches!(c, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F);
    let hangul = |c: u32| matches!(c, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF);
    let han = |c: u32| matches!(c, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF);
    let japanese = || pick(0, ["Yu Gothic UI", "Meiryo UI"]);
    if s.chars().any(rtl_char) {
        Some("Segoe UI")
    } else if has(kana) {
        Some(japanese())
    } else if has(hangul) {
        Some(pick(1, ["Malgun Gothic", "Gulim"]))
    } else if has(han) {
        Some(match i18n::current() {
            Lang::Ja => japanese(),
            Lang::ZhTw => pick(3, ["Microsoft JhengHei UI", "Microsoft JhengHei"]),
            _ => pick(2, ["Microsoft YaHei UI", "Microsoft YaHei"]),
        })
    } else {
        None
    }
}

/// A font of face `face`, `px` pixels high (cell height negative: the em size), weight 400 or 600.
pub fn font(face: &str, px: i32, weight: i32) -> HFONT {
    let w = crate::win::wide(face);
    // SAFETY: w is null-terminated and outlives the call.
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            windows::core::PCWSTR(w.as_ptr()),
        )
    }
}

/// The system has a font named `want` (GDI does not substitute another for it).
fn face_exists(want: &str) -> bool {
    let f = font(want, 16, 400);
    // SAFETY: a temporary font selected into a temporary DC, all released.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, f.into());
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(dc, Some(&mut buf)).max(0) as usize;
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(f.into());
        String::from_utf16_lossy(&buf[..n.min(64)]).trim_end_matches('\0').eq_ignore_ascii_case(want)
    }
}

/// A Chinese or Japanese character or punctuation mark (also Korean jamo blocks): a line may break next to it.
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x2FFF | 0x3000..=0x30FF | 0x3100..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF)
}

/// Text broken into lines that fit a width.
#[derive(Clone, Debug, Default)]
pub struct Wrapped {
    pub lines: Vec<String>,
    pub line_h: i32,
}

impl Wrapped {
    pub fn h(&self) -> i32 {
        self.line_h * self.lines.len().max(1) as i32
    }
}

/// Selects a font into a DC for the guard's lifetime.
pub struct Select {
    dc: HDC,
    old: windows::Win32::Graphics::Gdi::HGDIOBJ,
}

impl Select {
    pub fn font(dc: HDC, font: HFONT) -> Select {
        // SAFETY: selecting a live font into a live DC; restored on drop.
        let old = unsafe { SelectObject(dc, font.into()) };
        Select { dc, old }
    }
}

impl Drop for Select {
    fn drop(&mut self) {
        // SAFETY: restores the previous object.
        unsafe { SelectObject(self.dc, self.old) };
    }
}

/// Drawing on `dc` is limited to a rect until this is dropped.
pub struct Clip(HDC, i32);

impl Clip {
    pub fn new(dc: HDC, r: windows::Win32::Foundation::RECT) -> Clip {
        // SAFETY: plain GDI state calls on a live DC; restored on drop.
        unsafe {
            let saved = windows::Win32::Graphics::Gdi::SaveDC(dc);
            let _ = windows::Win32::Graphics::Gdi::IntersectClipRect(dc, r.left, r.top, r.right, r.bottom);
            Clip(dc, saved)
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        // SAFETY: restores the state saved in `new`.
        let _ = unsafe { windows::Win32::Graphics::Gdi::RestoreDC(self.0, self.1) };
    }
}

/// Width of `s` in the DC's current font.
pub fn width(dc: HDC, s: &str) -> i32 {
    let w = utf16(s);
    let mut sz = SIZE::default();
    // SAFETY: w is a valid UTF-16 slice; sz is a valid out-pointer.
    let _ = unsafe { GetTextExtentPoint32W(dc, &w, &mut sz) };
    sz.cx
}

/// Line height of the DC's current font.
pub fn line_height(dc: HDC) -> i32 {
    let mut tm = TEXTMETRICW::default();
    // SAFETY: tm is a valid out-pointer.
    let _ = unsafe { GetTextMetricsW(dc, &mut tm) };
    (tm.tmHeight + tm.tmExternalLeading).max(1)
}

/// Ascent (pixels above the baseline) of the DC's current font.
pub fn ascent(dc: HDC) -> i32 {
    let mut tm = TEXTMETRICW::default();
    // SAFETY: tm is a valid out-pointer.
    let _ = unsafe { GetTextMetricsW(dc, &mut tm) };
    tm.tmAscent
}

/// Greedy word wrap of `text` at `max_w` pixels with `font`. Long words are broken by characters. Chinese and
/// Japanese, written without spaces, may break between any two characters, but never before closing punctuation
/// ("。", "」") or after an opening bracket.
pub fn wrap(dc: HDC, font: HFONT, text: &str, max_w: i32) -> Wrapped {
    let _sel = Select::font(dc, font);
    let mut lines = Vec::new();
    for para in text.replace("\r\n", "\n").split('\n') {
        let mut line = String::new();
        for (sep, word) in pieces(para) {
            let candidate = if line.is_empty() { word.clone() } else { format!("{line}{sep}{word}") };
            if width(dc, &candidate) <= max_w {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // The word alone may still be too wide: break it.
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if width(dc, &piece) > max_w && piece.chars().count() > 1 {
                    piece.pop();
                    lines.push(std::mem::take(&mut piece));
                    piece.push(ch);
                }
            }
            line = piece;
        }
        lines.push(line);
    }
    Wrapped { lines, line_h: line_height(dc) }
}

/// A paragraph cut where a line may break: each piece with the spaces that join it to the one before.
fn pieces(para: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = para.chars().collect();
    piece_ranges(&chars).into_iter().map(|(s, w, e)| (chars[s..w].iter().collect(), chars[w..e].iter().collect())).collect()
}

/// [`pieces`] as character positions: (first joining space, first character of the piece, end). Lines break at
/// spaces and, for Chinese and Japanese (written without spaces), between any two characters, but never before
/// closing punctuation ("。", "」") or after an opening bracket.
fn piece_ranges(chars: &[char]) -> Vec<(usize, usize, usize)> {
    let no_start = |c: char| "、。，．・：；？！）」』】〉》〕］｝ー～…ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ々,.;:!?)".contains(c);
    let no_end = |c: char| "（「『【〈《〔［｛(“‘".contains(c);
    let mut out = Vec::new();
    // The piece being built: its spaces are s..w, its word w..i.
    let (mut s, mut w) = (0, 0);
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' {
            if w < i {
                out.push((s, w, i));
                s = i;
            }
            w = i + 1;
            continue;
        }
        let last = (w < i).then(|| chars[i - 1]);
        if last.is_some_and(|l| !no_end(l) && !no_start(c) && (is_cjk(c) || is_cjk(l))) {
            out.push((s, w, i));
            s = i;
            w = i;
        }
    }
    if s < chars.len() {
        out.push((s, w.min(chars.len()), chars.len()));
    }
    out
}

/// Greedy wrap of `chars` into lines no wider than `max_w`, as (first character, length) per line, with the same
/// rules as [`wrap`]: lines break at spaces (spaces at a break belong to neither line; a paragraph keeps its
/// indent), between Chinese or Japanese characters, and inside a word only when the word alone is too wide; `\n`
/// always breaks. `width(a, b)` measures characters `a..b` (so styled runs can be measured in their own fonts).
pub fn wrap_ranges(chars: &[char], max_w: i32, mut width: impl FnMut(usize, usize) -> i32) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut p0 = 0;
    loop {
        let p1 = chars[p0..].iter().position(|&c| c == '\n').map_or(chars.len(), |k| p0 + k);
        let mut line: Option<(usize, usize)> = None;
        for (k, (s, w, e)) in piece_ranges(&chars[p0..p1]).into_iter().enumerate() {
            let (s, w, e) = (p0 + s, p0 + w, p0 + e);
            if w == e {
                continue; // trailing spaces
            }
            let start = match line {
                Some((a, _)) => a,
                None if k == 0 => s,
                None => w,
            };
            if width(start, e) <= max_w {
                line = Some((start, e));
                continue;
            }
            if let Some((a, b)) = line.take() {
                lines.push((a, b - a));
            }
            // The piece alone; still too wide: break it by characters (at least one per line).
            let mut a = w;
            while a < e && width(a, e) > max_w {
                let mut b = a + 1;
                while b < e && width(a, b + 1) <= max_w {
                    b += 1;
                }
                lines.push((a, b - a));
                a = b;
            }
            if a < e {
                line = Some((a, e));
            }
        }
        let (a, b) = line.unwrap_or((p0, p0));
        lines.push((a, b - a));
        if p1 >= chars.len() {
            break;
        }
        p0 = p1 + 1;
    }
    lines
}

/// Draw wrapped lines at (x, y), showing at most `max_chars` characters (for the typing effect).
pub fn draw_wrapped(dc: HDC, font: HFONT, wrapped: &Wrapped, x: i32, y: i32, color: u32, max_chars: usize) {
    let _sel = Select::font(dc, font);
    // SAFETY: plain GDI state on a live DC.
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(color));
    }
    let mut left = max_chars;
    for (i, line) in wrapped.lines.iter().enumerate() {
        if left == 0 {
            break;
        }
        let shown: String = line.chars().take(left).collect();
        left = left.saturating_sub(line.chars().count());
        let mut w = utf16(&shown);
        let top = y + i as i32 * wrapped.line_h;
        let mut r = RECT { left: x, top, right: x + 10_000, bottom: top + wrapped.line_h };
        // SAFETY: w is a mutable UTF-16 buffer; r is a valid rect.
        unsafe { DrawTextW(dc, &mut w, &mut r, DT_NOPREFIX | DT_SINGLELINE | direction(line)) };
    }
}

/// Draw one line of text vertically centred in `r`, ellipsised if too long.
pub fn draw_line(dc: HDC, font: HFONT, s: &str, r: RECT, color: u32, extra: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT) {
    let _sel = Select::font(dc, font);
    let mut w = utf16(s);
    let mut r = r;
    // SAFETY: plain GDI calls on a live DC with local buffers.
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(color));
        DrawTextW(dc, &mut w, &mut r, DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | direction(s) | extra);
    }
}

/// Width of a run of characters in the DC's current font.
pub fn width_chars(dc: HDC, chars: &[char]) -> i32 {
    let s: String = chars.iter().collect();
    width(dc, &s)
}

/// The x of every character boundary of `chars` in the DC's current font: `len + 1` values, the first 0.
pub fn stops(dc: HDC, chars: &[char]) -> Vec<i32> {
    let mut out = Vec::with_capacity(chars.len() + 1);
    out.push(0);
    if chars.is_empty() {
        return out;
    }
    let s: String = chars.iter().collect();
    let w = utf16(&s);
    let mut fit = 0i32;
    let mut dx = vec![0i32; w.len()];
    let mut sz = SIZE::default();
    // SAFETY: dx has one slot per UTF-16 unit of w; the out-pointers are valid locals.
    let ok = unsafe { GetTextExtentExPointW(dc, windows::core::PCWSTR(w.as_ptr()), w.len() as i32, i32::MAX, Some(&mut fit), Some(dx.as_mut_ptr()), &mut sz) }.as_bool();
    if !ok {
        // Fall back to measuring each prefix.
        for k in 1..=chars.len() {
            out.push(width_chars(dc, &chars[..k]));
        }
        return out;
    }
    // dx[i] is the extent after UTF-16 unit i: a character ends at its last unit.
    let mut unit = 0;
    for c in chars {
        unit += c.len_utf16();
        out.push(dx[unit - 1]);
    }
    out
}

/// Draw `s` with its top-left at (x, y) in a line `h` high, in the DC's current colours (no clipping).
pub fn draw_run(dc: HDC, font: HFONT, s: &str, x: i32, y: i32, h: i32, color: u32) {
    let _sel = Select::font(dc, font);
    let mut w = utf16(s);
    let mut r = RECT { left: x, top: y, right: x + 10_000, bottom: y + h };
    // SAFETY: plain GDI calls on a live DC with local buffers.
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(color));
        DrawTextW(dc, &mut w, &mut r, DT_NOPREFIX | DT_SINGLELINE | DT_NOCLIP | direction(s));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_and_japanese_break_between_characters_but_not_before_punctuation() {
        let words = |s: &str| pieces(s).into_iter().map(|(sep, w)| format!("{sep}{w}")).collect::<Vec<_>>();
        assert_eq!(words("Shift+Win+F: tap = quick bar"), ["Shift+Win+F:", " tap", " =", " quick", " bar"]);
        assert_eq!(words("Foxyは止まります。クリック"), ["Foxy", "は", "止", "ま", "り", "ま", "す。", "ク", "リッ", "ク"], "small kana stay with the one before");
        assert_eq!(words("Esc、［停止］で"), ["Esc、", "［停", "止］", "で"]);
        assert_eq!(words("  two  spaces"), ["  two", "  spaces"]);
        assert_eq!(words("안녕 하세요"), ["안녕", " 하세요"], "Korean keeps its spaces");
    }

    /// `wrap_ranges` with every character 10 px wide, as the lines' text.
    fn wrapped(s: &str, max_w: i32) -> Vec<String> {
        let chars: Vec<char> = s.chars().collect();
        wrap_ranges(&chars, max_w, |a, b| (b - a) as i32 * 10).into_iter().map(|(a, n)| chars[a..a + n].iter().collect()).collect()
    }

    #[test]
    fn ranges_wrap_at_spaces_and_keep_paragraphs() {
        assert_eq!(wrapped("hello world foo", 110), ["hello world", "foo"], "the space at the break belongs to neither line");
        assert_eq!(wrapped("one\n\ntwo", 100), ["one", "", "two"]);
        assert_eq!(wrapped("  • indented item", 300), ["  • indented item"], "a paragraph keeps its indent");
        assert_eq!(wrapped("trailing   ", 300), ["trailing"]);
        assert_eq!(wrapped("abcdefghij", 40), ["abcd", "efgh", "ij"], "a word wider than a line breaks by characters");
        assert_eq!(wrapped("", 100), [""]);
    }

    #[test]
    fn ranges_break_chinese_and_japanese_between_characters() {
        let lines = wrapped("これはテストです。次の文", 40);
        assert!(lines.iter().all(|l| l.chars().count() <= 4), "{lines:?}");
        assert!(lines.iter().all(|l| !l.starts_with('。')), "no line starts with closing punctuation: {lines:?}");
        assert_eq!(lines.concat(), "これはテストです。次の文", "nothing is lost (no spaces to drop)");
        assert_eq!(wrapped("中文没有空格也能换行", 50), ["中文没有空", "格也能换行"]);
    }

    #[test]
    fn direction_follows_the_first_letter() {
        assert!(is_rtl("الإعدادات"));
        assert!(is_rtl("  «12» يستمع Foxy"), "quotes, digits and spaces are neutral, then Arabic");
        assert!(!is_rtl("Ctrl+Alt+F"));
        assert!(!is_rtl("Foxy يستمع"), "the first letter is Latin");
        assert!(!is_rtl("設定"));
        assert!(!is_rtl("123"));
    }
}
