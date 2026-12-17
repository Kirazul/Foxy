//! GDI text helpers: measuring, word wrapping (so typed-out text never reflows) and drawing.

use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    DRAW_TEXT_FORMAT, DT_END_ELLIPSIS, DT_NOCLIP, DT_NOPREFIX, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER, DrawTextW, GetTextExtentExPointW, GetTextExtentPoint32W, GetTextMetricsW, HDC,
    HFONT, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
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

/// DT_RTLREADING for right-to-left text: text that starts with Arabic, or any text with Arabic in it while the
/// interface is Arabic (“Foxy يحتاج…” starts with a Latin word but is an Arabic sentence).
fn direction(s: &str) -> DRAW_TEXT_FORMAT {
    if is_rtl(s) || (foxy_core::i18n::rtl() && s.chars().any(rtl_char)) { DT_RTLREADING } else { DRAW_TEXT_FORMAT(0) }
}

/// Text broken into lines that fit a width.
#[derive(Clone, Debug, Default)]
pub struct Wrapped {
    pub lines: Vec<String>,
    /// Widest line in pixels.
    pub w: i32,
    pub line_h: i32,
}

impl Wrapped {
    pub fn h(&self) -> i32 {
        self.line_h * self.lines.len().max(1) as i32
    }

    /// Total characters (as typed out).
    pub fn chars(&self) -> usize {
        self.lines.iter().map(|l| l.chars().count()).sum()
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
    let w = lines.iter().map(|l| width(dc, l)).max().unwrap_or(0);
    Wrapped { lines, w, line_h: line_height(dc) }
}

/// A paragraph cut where a line may break: each piece with the spaces that join it to the one before.
fn pieces(para: &str) -> Vec<(String, String)> {
    // Chinese and Japanese characters and punctuation: a line may break next to them.
    let cjk = |c: char| matches!(c as u32, 0x2E80..=0x2FFF | 0x3000..=0x30FF | 0x3100..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF);
    let no_start = |c: char| "、。，．・：；？！）」』】〉》〕］｝ー～…ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ々,.;:!?)".contains(c);
    let no_end = |c: char| "（「『【〈《〔［｛(“‘".contains(c);
    let mut out = Vec::new();
    let (mut sep, mut word) = (String::new(), String::new());
    for c in para.chars() {
        if c == ' ' {
            if !word.is_empty() {
                out.push((std::mem::take(&mut sep), std::mem::take(&mut word)));
            }
            sep.push(' ');
            continue;
        }
        let last = word.chars().last();
        let split = last.is_some_and(|l| !no_end(l) && !no_start(c) && (cjk(c) || cjk(l)));
        if split {
            out.push((std::mem::take(&mut sep), std::mem::take(&mut word)));
        }
        word.push(c);
    }
    if !word.is_empty() || !sep.is_empty() {
        out.push((sep, word));
    }
    out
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
