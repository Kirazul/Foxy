//! GDI text helpers: measuring, word wrapping (so typed-out text never reflows) and drawing.

use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW, GetTextExtentPoint32W, GetTextMetricsW, HDC,
    HFONT, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};

use crate::win::{rgb, utf16};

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

/// Greedy word wrap of `text` at `max_w` pixels with `font`. Long words are broken by characters.
pub fn wrap(dc: HDC, font: HFONT, text: &str, max_w: i32) -> Wrapped {
    let _sel = Select::font(dc, font);
    let mut lines = Vec::new();
    for para in text.replace("\r\n", "\n").split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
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
        unsafe { DrawTextW(dc, &mut w, &mut r, DT_NOPREFIX | DT_SINGLELINE) };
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
        DrawTextW(dc, &mut w, &mut r, DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | extra);
    }
}
