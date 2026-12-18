//! Foxy's ink overlay (Guide mode): the marks of `foxy_core::ghost::ink` (point with a label, circle, arrow,
//! highlight, strokes) drawn in Foxy orange on a click-through layered window above everything.
//!
//! One thread, started once. It blocks in `ink::wait_change` while there is nothing to show (no window, no timer,
//! no CPU); while marks are up it keeps a window sized to them and pumps its messages.

use std::sync::OnceLock;
use std::time::Duration;

use foxy_core::ghost::ink::{self, Mark};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{DT_LEFT, DT_SINGLELINE, DT_VCENTER};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, TranslateMessage, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::gfx::{self, RectF};
use crate::{text, theme, ui, win};

static STARTED: OnceLock<()> = OnceLock::new();

/// Starts the ink overlay thread (once; later calls do nothing).
pub fn start() {
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("foxy-ink".into()).spawn(run);
    });
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    // SAFETY: default handling for our own window.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn run() {
    let class = ui::register_class("FoxyInk", Some(proc_));
    let mut window: Option<HWND> = None;
    let mut version = 0;
    loop {
        // With marks up, wake often enough to pump the window's messages; otherwise sleep until something changes.
        let timeout = if window.is_some() { Duration::from_millis(50) } else { Duration::from_secs(3600) };
        let now = ink::wait_change(version, timeout);
        if let Some(h) = window {
            pump(h);
        }
        if now == version {
            continue;
        }
        version = now;
        let (_, marks) = ink::current();
        if marks.is_empty() {
            if let Some(h) = window.take() {
                // SAFETY: our own window, on its own thread.
                unsafe {
                    let _ = DestroyWindow(h);
                }
            }
            continue;
        }
        let h = match window {
            Some(h) => h,
            None => {
                let Ok(h) = ui::create(&class, WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, WS_POPUP) else {
                    continue;
                };
                // Shown first: display affinity and DWM attributes are only ever set on a visible window.
                render(h, &marks);
                win::exclude_from_capture(h);
                win::dwm_plain(h);
                window = Some(h);
                continue;
            }
        };
        render(h, &marks);
    }
}

fn pump(h: HWND) {
    let mut msg = MSG::default();
    // SAFETY: standard non-blocking pump for our own window.
    unsafe {
        while PeekMessageW(&mut msg, Some(h), 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The screen area the marks cover (with room for strokes, rings and labels).
fn bounds(marks: &[Mark], pad: i32, label_w: i32) -> (i32, i32, i32, i32) {
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut add = |x: i32, y: i32| {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    };
    for m in marks {
        match m {
            Mark::Point { at, .. } => add(at.0, at.1),
            Mark::Circle { center, radius, .. } => {
                add(center.0 - radius, center.1 - radius);
                add(center.0 + radius, center.1 + radius);
            }
            Mark::Arrow { from, to, .. } => {
                add(from.0, from.1);
                add(to.0, to.1);
            }
            Mark::Highlight { rect, .. } => {
                add(rect.x, rect.y);
                add(rect.x + rect.w, rect.y + rect.h);
            }
            Mark::Stroke { points } => points.iter().for_each(|p| add(p.0, p.1)),
        }
        if !m.label().is_empty() {
            let (ax, ay) = m.anchor();
            add(ax + label_w, ay + pad * 2);
        }
    }
    (x0 - pad, y0 - pad, x1 + pad, y1 + pad)
}

fn render(h: HWND, marks: &[Mark]) {
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let p = |d: f64| win::scale(d, dpi);
    let (x0, y0, x1, y1) = bounds(marks, p(24.0), p(320.0));
    let (w, hgt) = ((x1 - x0).clamp(1, 16384), (y1 - y0).clamp(1, 16384));
    let Some(mut dib) = win::Dib::new(w, hgt) else { return };
    let local = |q: (i32, i32)| ((q.0 - x0) as f32, (q.1 - y0) as f32);
    let line = p(3.0) as f32;
    let accent = theme::ACCENT;
    {
        let px = dib.px();
        gfx::clear_transparent(px);
        for m in marks {
            match m {
                Mark::Point { at, .. } => {
                    let c = local(*at);
                    gfx::fill_circle(px, w, hgt, c.0, c.1, p(14.0) as f32, accent, 0.25);
                    gfx::fill_circle(px, w, hgt, c.0, c.1, p(6.0) as f32, accent, 1.0);
                    gfx::stroke_circle(px, w, hgt, c.0, c.1, p(7.0) as f32, p(2.0) as f32, 0xFFFFFF, 1.0);
                }
                Mark::Circle { center, radius, .. } => {
                    let c = local(*center);
                    gfx::stroke_circle(px, w, hgt, c.0, c.1, *radius as f32, line + 2.0, 0xFFFFFF, 0.9);
                    gfx::stroke_circle(px, w, hgt, c.0, c.1, *radius as f32, line, accent, 1.0);
                }
                Mark::Arrow { from, to, .. } => {
                    let (a, b) = (local(*from), local(*to));
                    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                    let len = (dx * dx + dy * dy).sqrt().max(1e-3);
                    let (ux, uy) = (dx / len, dy / len);
                    let head = (p(16.0) as f32).min(len * 0.6);
                    let base = (b.0 - ux * head, b.1 - uy * head);
                    gfx::stroke_line(px, w, hgt, a, base, line + 2.0, 0xFFFFFF, 0.9);
                    gfx::stroke_line(px, w, hgt, a, base, line, accent, 1.0);
                    let wing = head * 0.55;
                    let tri = [b, (base.0 - uy * wing, base.1 + ux * wing), (base.0 + uy * wing, base.1 - ux * wing)];
                    gfx::fill_polygon(px, w, hgt, &tri, accent, 1.0);
                }
                Mark::Highlight { rect, .. } => {
                    let (x, y) = local((rect.x, rect.y));
                    let r = RectF::new(x, y, rect.w as f32, rect.h as f32);
                    gfx::fill_round_rect(px, w, hgt, r, p(6.0) as f32, accent, 0.16);
                    gfx::stroke_round_rect(px, w, hgt, r, p(6.0) as f32, p(2.0) as f32, accent, 1.0);
                }
                Mark::Stroke { points } => {
                    for seg in points.windows(2) {
                        gfx::stroke_line(px, w, hgt, local(seg[0]), local(seg[1]), line, accent, 1.0);
                    }
                    if let [only] = points.as_slice() {
                        let c = local(*only);
                        gfx::fill_circle(px, w, hgt, c.0, c.1, line, accent, 1.0);
                    }
                }
            }
        }
    }
    // Labels: an orange pill with white text next to each mark's anchor, as on Foxy's pointer.
    let font = win::Font::ui(13.0, 600, dpi);
    for m in marks.iter().filter(|m| !m.label().is_empty()) {
        let label = foxy_core::clip(m.label(), 48);
        let tw = {
            let _sel = text::Select::font(dib.dc, font.0);
            text::width(dib.dc, &label)
        };
        let (ax, ay) = local(m.anchor());
        let (x, y) = (ax as i32 + p(12.0), ay as i32 + p(10.0));
        let (pw, ph) = ((tw + 2 * p(10.0)).min(w - x - 1).max(1), p(24.0));
        {
            let px = dib.px();
            let r = RectF::new(x as f32, y as f32, pw as f32, ph as f32);
            gfx::shadow(px, w, hgt, r, ph as f32 / 2.0, p(1.5) as f32, p(4.0) as f32, 0x1A0D04, 0.35);
            gfx::fill_round_rect(px, w, hgt, r, ph as f32 / 2.0, accent, 1.0);
        }
        let saved = dib.px().to_vec();
        let rc = RECT { left: x + p(10.0), top: y, right: x + pw - p(8.0), bottom: y + ph };
        text::draw_line(dib.dc, font.0, &label, rc, theme::ON_ACCENT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        gfx::restore_alpha(dib.px(), &saved);
    }
    dib.present(h, x0, y0, 255);
    // SAFETY: our own window: shown without activation, above other topmost windows.
    unsafe {
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_cover_every_mark_and_label() {
        let marks = vec![
            Mark::Circle { center: (100, 100), radius: 20, label: String::new() },
            Mark::Arrow { from: (300, 50), to: (200, 200), label: "here".into() },
        ];
        let (x0, y0, x1, y1) = bounds(&marks, 10, 150);
        assert_eq!((x0, y0), (70, 40));
        assert_eq!(x1, 200 + 150 + 10);
        assert_eq!(y1, 200 + 20 + 10);
    }
}
