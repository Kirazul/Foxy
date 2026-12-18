//! A short notice in Foxy's own style, for the rare times Foxy has something to say before his face is up (the
//! system's message box looked out of place): a card on the raised surface with 8 px corners, a hairline and a
//! soft shadow, "Foxy" over the text, and an orange OK. Enter, Space, Esc or the button close it. It blocks the
//! calling thread until then, like `MessageBoxW`; it is shown on the monitor with the mouse, at its DPI, in the
//! app theme, and fades in.

use std::cell::RefCell;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_CENTER, DT_LEFT, DeleteObject};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST, IDC_ARROW, IDC_HAND, KillTimer,
    LoadCursorW, MSG, PostQuitMessage, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR, WM_TIMER, WS_EX_LAYERED, WS_EX_TOPMOST, WS_POPUP,
};

use crate::gfx::{self, RectF};
use crate::theme::{self, ACCENT, ACCENT_HOVER, ON_ACCENT};
use crate::win::{self, Dib, Monitor};
use crate::{text, ui};

/// Sizes in DIP.
const W: f64 = 380.0;
const PAD: f64 = 22.0;
const SHADOW: f64 = 24.0;
const BUTTON: (f64, f64) = (88.0, 32.0);
const IN_MS: f64 = 140.0;

struct Notice {
    hwnd: HWND,
    frame: [Vec<u32>; 2],
    dib: Dib,
    button: RECT,
    hot: bool,
    pos: (i32, i32),
    opened: Instant,
    done: bool,
}

thread_local! {
    static OPEN: RefCell<Option<Notice>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Notice) -> R) -> Option<R> {
    OPEN.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// Show `text` and wait until the user closes it.
pub fn show(text: &str) {
    let mon = Monitor::at_cursor();
    let Some((frames, w, h, button)) = draw(text, theme::current(), mon.dpi) else { return };
    let pos = (mon.work.x + (mon.work.w - w) / 2, mon.work.y + (mon.work.h - h) * 2 / 5);
    let cls = ui::register_class("FoxyFaceNotice", Some(notice_proc));
    // Layered from birth and never restyled; a normal (not tool) window, so it is in Alt+Tab while it waits.
    let Ok(hwnd) = ui::create(&cls, WS_EX_LAYERED | WS_EX_TOPMOST, WS_POPUP) else { return };
    let Some(dib) = Dib::new(w, h) else { return };
    OPEN.with(|s| *s.borrow_mut() = Some(Notice { hwnd, frame: frames, dib, button, hot: false, pos, opened: Instant::now(), done: false }));
    with(Notice::present);
    // SAFETY: our own window, shown and given the keyboard (the user just launched Foxy, so it may).
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        win::exclude_from_capture(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        SetTimer(Some(hwnd), 1, 15, None);
    }
    let mut msg = MSG::default();
    while !with(|n| n.done).unwrap_or(true) {
        // SAFETY: a standard message loop on this thread.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            // SAFETY: hand the quit on.
            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            break;
        }
        // SAFETY: as above.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    OPEN.with(|s| s.borrow_mut().take());
    // SAFETY: our own window.
    let _ = unsafe { DestroyWindow(hwnd) };
}

/// Pure drawing: the notice at rest with the button plain and hovered, its size and the button's rect.
fn draw(body: &str, t: theme::Theme, dpi: u32) -> Option<([Vec<u32>; 2], i32, i32, RECT)> {
    let p = |d: f64| win::scale(d, dpi);
    let face = win::ui_face();
    let fonts = [text::font(face, p(15.0), 600), text::font(text::script_face(body).unwrap_or(face), p(14.0), 400), text::font(face, p(14.0), 600)];
    let m = p(SHADOW);
    let card_w = p(W);
    let probe = Dib::new(1, 1)?;
    let wrapped = text::wrap(probe.dc, fonts[1], body, card_w - 2 * p(PAD));
    let title_h = p(22.0);
    let card_h = p(PAD) + title_h + p(6.0) + wrapped.h() + p(20.0) + p(BUTTON.1) + p(PAD) - p(4.0);
    let (w, h) = (card_w + 2 * m, card_h + 2 * m);
    let card = RectF::new(m as f32, m as f32, card_w as f32, card_h as f32);
    let button = RECT { left: m + card_w - p(PAD) - p(BUTTON.0), top: m + card_h - p(PAD) + p(4.0) - p(BUTTON.1), right: m + card_w - p(PAD), bottom: m + card_h - p(PAD) + p(4.0) };
    let rtl = text::reads_rtl(body);
    let frames = [false, true].map(|hot| {
        let Some(mut dib) = Dib::new(w, h) else { return vec![0; (w * h) as usize] };
        {
            let px = dib.px();
            let (near, far) = if t.dark { (0.32, 0.42) } else { (0.08, 0.16) };
            gfx::shadow(px, w, h, card, p(8.0) as f32, p(1.0) as f32, p(2.0) as f32, 0, near);
            gfx::shadow(px, w, h, card, p(8.0) as f32, p(8.0) as f32, p(20.0) as f32, 0, far);
            gfx::fill_round_rect(px, w, h, card, p(8.0) as f32, t.border, 1.0);
            let inner = RectF::new(card.x + 1.0, card.y + 1.0, card.w - 2.0, card.h - 2.0);
            gfx::fill_round_rect(px, w, h, inner, p(8.0) as f32 - 1.0, if t.dark { t.raised } else { 0xFFFFFF }, 1.0);
            let b = RectF::new(button.left as f32, button.top as f32, (button.right - button.left) as f32, (button.bottom - button.top) as f32);
            gfx::fill_round_rect(px, w, h, b, p(8.0) as f32, if hot { ACCENT_HOVER } else { ACCENT }, 1.0);
        }
        let saved = dib.px().to_vec();
        let (l, r) = (m + p(PAD), m + card_w - p(PAD));
        let top = m + p(PAD);
        let align = if rtl { windows::Win32::Graphics::Gdi::DT_RIGHT } else { DT_LEFT };
        text::draw_line(dib.dc, fonts[0], "Foxy", RECT { left: l, top, right: r, bottom: top + title_h }, t.text, align);
        let y = top + title_h + p(6.0);
        for (i, line) in wrapped.lines.iter().enumerate() {
            let ly = y + i as i32 * wrapped.line_h;
            text::draw_line(dib.dc, fonts[1], line, RECT { left: l, top: ly, right: r, bottom: ly + wrapped.line_h }, t.secondary, align);
        }
        text::draw_line(dib.dc, fonts[2], foxy_core::i18n::t(foxy_core::i18n::Msg::NoticeOk), button, ON_ACCENT, DT_CENTER);
        gfx::restore_alpha(dib.px(), &saved);
        dib.px().to_vec()
    });
    for f in fonts {
        // SAFETY: fonts we created, no longer selected.
        let _ = unsafe { DeleteObject(f.into()) };
    }
    Some((frames, w, h, button))
}

impl Notice {
    fn present(&mut self) -> bool {
        let k = (self.opened.elapsed().as_secs_f64() * 1000.0 / IN_MS).min(1.0);
        let e = crate::anim::EASE_OUT.ease(k);
        let (w, h) = (self.dib.w, self.dib.h);
        let src = &self.frame[self.hot as usize];
        if k < 1.0 {
            gfx::scale_about(self.dib.px(), src, w, h, 0.97 + 0.03 * e as f32, (w as f32 / 2.0, h as f32 / 2.0));
        } else {
            self.dib.px().copy_from_slice(src);
        }
        let _ = self.dib.present(self.hwnd, self.pos.0, self.pos.1, (255.0 * e) as u8);
        k < 1.0
    }

    fn on_button(&self, lp: LPARAM) -> bool {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let b = self.button;
        x >= b.left && x < b.right && y >= b.top && y < b.bottom
    }
}

unsafe extern "system" fn notice_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            if !with(Notice::present).unwrap_or(false) {
                // SAFETY: our own timer.
                let _ = unsafe { KillTimer(Some(hwnd), 1) };
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hand = with(|n| n.hot).unwrap_or(false);
            // SAFETY: system cursors.
            unsafe {
                if let Ok(c) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            with(|n| {
                let hot = n.on_button(lp);
                if hot != n.hot {
                    n.hot = hot;
                    n.present();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => LRESULT(0),
        WM_LBUTTONUP => {
            with(|n| n.done |= n.on_button(lp));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_RETURN.0 || vk == VK_SPACE.0 || vk == VK_ESCAPE.0 {
                with(|n| n.done = true);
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

    /// `FOXY_NOTICE_GALLERY=<dir> cargo test -p foxy-face notice::tests::gallery -- --ignored`
    #[test]
    #[ignore]
    fn gallery() {
        let Ok(dir) = std::env::var("FOXY_NOTICE_GALLERY") else { return };
        let texts = [
            ("en", "Foxy is already running. Press Win+Shift+F or click him at the edge of your screen."),
            ("ar", "فوكسي يعمل بالفعل. اضغط Win+Shift+F أو انقر عليه عند حافة الشاشة."),
        ];
        for dpi in [96u32, 144, 192] {
            for (tn, t) in [("dark", theme::DARK), ("light", theme::LIGHT)] {
                for (name, body) in texts {
                    let (frames, w, h, _) = draw(body, t, dpi).unwrap();
                    let bg = if t.dark { 0x1C1C1A } else { 0xE8E6E0 };
                    let out: Vec<u32> = frames[1].iter().map(|&p| gfx::over(0xFF00_0000 | bg, p, 256)).collect();
                    let mut f = Vec::new();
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
                    for p in &out {
                        f.extend_from_slice(&p.to_le_bytes());
                    }
                    std::fs::write(format!("{dir}/{dpi}-{tn}-{name}.bmp"), f).unwrap();
                }
            }
        }
    }
}
