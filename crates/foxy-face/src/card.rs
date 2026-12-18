//! The approval card: a small dark rounded window next to Foxy with the question and two real buttons,
//! "Allow" (default, Enter) and "Deny" (Esc). It takes focus, answers with `FaceEvent::Approval`, then gives
//! the foreground back. Several requests queue up and are asked one at a time; a request can be withdrawn
//! with [`cancel`].
//!
//! Because the card takes focus with Allow as the default, keys and clicks are ignored for the first
//! [`INPUT_GUARD`] after a card appears: a user typing elsewhere must not approve something by accident.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use foxy_core::Rect;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_CENTER, DT_LEFT, ScreenToClient};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GetCursorPos, HWND_TOPMOST, IDC_ARROW, IDC_HAND, LoadCursorW, SW_HIDE, SWP_SHOWWINDOW,
    SetCursor, SetWindowPos, ShowWindow, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_SETCURSOR, WM_SYSKEYDOWN, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use foxy_core::i18n::{self, Msg, t};

use crate::gfx::{self, RectF};
use crate::overlay::{self, Anchor};
use crate::text::{self, Wrapped};
use crate::theme::{self, ACCENT, ACCENT_HOVER, ACCENT_PRESSED, ON_ACCENT, Theme};
use crate::win::{self, Dib, Font, Monitor};
use crate::{FaceEvent, bubble, ui};

/// How long a freshly shown card ignores Enter/Space/Esc and button clicks.
pub const INPUT_GUARD: Duration = Duration::from_millis(600);

/// True once a card shown at `shown_at` may take an answer. No card on screen: never.
fn input_ready(shown_at: Option<Instant>, now: Instant) -> bool {
    shown_at.is_some_and(|t| now.saturating_duration_since(t) >= INPUT_GUARD)
}

/// What [`Queue::cancel`] found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cancelled {
    /// The request was on screen; it is gone and the screen slot is free.
    Current,
    /// The request was waiting; it was dropped.
    Queued,
    /// No such request (already answered, or never asked).
    Unknown,
}

/// Approval requests: the one on screen and the ones waiting, in order. Pure bookkeeping, no Win32.
#[derive(Default, Debug)]
struct Queue {
    current: Option<(u64, String)>,
    pending: VecDeque<(u64, String)>,
}

impl Queue {
    /// Add a request. Returns true when nothing is on screen, i.e. it should be shown now via [`Queue::advance`].
    /// A request whose id is already open is ignored (returns false).
    fn push(&mut self, id: u64, text: &str) -> bool {
        if self.contains(id) {
            return false;
        }
        self.pending.push_back((id, text.to_string()));
        self.current.is_none()
    }

    fn contains(&self, id: u64) -> bool {
        self.current.as_ref().is_some_and(|c| c.0 == id) || self.pending.iter().any(|p| p.0 == id)
    }

    /// Put the next waiting request on screen if the slot is free. Returns the request now on screen, if any.
    fn advance(&mut self) -> Option<&(u64, String)> {
        if self.current.is_none() {
            self.current = self.pending.pop_front();
        }
        self.current.as_ref()
    }

    /// The request on screen was answered: free the slot and return its id.
    fn finish(&mut self) -> Option<u64> {
        self.current.take().map(|(id, _)| id)
    }

    /// Withdraw a request, wherever it is.
    fn cancel(&mut self, id: u64) -> Cancelled {
        if self.current.as_ref().is_some_and(|c| c.0 == id) {
            self.current = None;
            Cancelled::Current
        } else if let Some(i) = self.pending.iter().position(|p| p.0 == id) {
            self.pending.remove(i);
            Cancelled::Queued
        } else {
            Cancelled::Unknown
        }
    }

    /// Empty everything; returns every open id, the one on screen first.
    fn drain_all(&mut self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.current.take().map(|(id, _)| id).into_iter().collect();
        ids.extend(self.pending.drain(..).map(|(id, _)| id));
        ids
    }

    fn text(&self) -> &str {
        self.current.as_ref().map_or("", |c| c.1.as_str())
    }
}


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Btn {
    Allow,
    Deny,
}

struct Fonts {
    /// Serif title, Foxy's voice.
    title: Font,
    body: Font,
    button: Font,
    hint: Font,
}

struct Layout {
    win: Rect,
    card: RectF,
    radius: f32,
    pad: i32,
    title_y: i32,
    title_h: i32,
    body: Wrapped,
    body_y: i32,
    allow: RectF,
    deny: RectF,
}

struct Card {
    hwnd: HWND,
    dpi: u32,
    fonts: Option<Fonts>,
    /// The language the fonts were made for (it picks the face).
    font_lang: foxy_core::i18n::Lang,
    queue: Queue,
    /// When the card on screen appeared (for [`INPUT_GUARD`]); `None` while hidden.
    shown_at: Option<Instant>,
    layout: Option<Layout>,
    dib: Option<Dib>,
    focus: Btn,
    hover: Option<Btn>,
    pressed: Option<Btn>,
    prev_fg: HWND,
    theme: Theme,
}

thread_local! {
    static STATE: RefCell<Option<Card>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Card) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn init() -> anyhow::Result<()> {
    let cls = ui::register_class("FoxyFaceCard", Some(card_proc));
    let hwnd = ui::create(&cls, WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, WS_POPUP)?;
    win::exclude_from_capture(hwnd);
    win::dwm_plain(hwnd);
    crate::guard::register(hwnd, "approval card", crate::guard::Kind::Layered, || with(|c| c.shown_at.is_some()), guard_close);
    STATE.with(|s| {
        *s.borrow_mut() = Some(Card {
            hwnd,
            dpi: 96,
            fonts: None,
            font_lang: foxy_core::i18n::Lang::Auto,
            queue: Queue::default(),
            shown_at: None,
            layout: None,
            dib: None,
            focus: Btn::Allow,
            hover: None,
            pressed: None,
            prev_fg: HWND::default(),
            theme: theme::DARK,
        })
    });
    Ok(())
}

pub fn destroy() {
    if let Some(hwnd) = with(|c| c.hwnd) {
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Ask the user to approve `text`; the answer comes back as `FaceEvent::Approval { id, .. }`. If another card is
/// on screen, this one waits its turn.
pub fn ask(id: u64, text: &str) {
    let hint = overlay::anchor_hint();
    let shown = with(|c| c.queue.push(id, text).then(|| c.show_next(hint))).flatten();
    if let Some(shown) = shown {
        finish_show(shown);
    }
}

/// Withdraw request `id` without an answer (no `FaceEvent` is sent). If its card is on screen it is hidden and
/// the next waiting request (if any) is shown; if it is waiting it is dropped; unknown ids are ignored.
pub fn cancel(id: u64) {
    let shown = with(|c| match c.queue.cancel(id) {
        Cancelled::Current => {
            c.hide();
            Some(c.show_next(overlay_hint_cached()))
        }
        Cancelled::Queued | Cancelled::Unknown => None,
    })
    .flatten();
    if let Some(shown) = shown {
        finish_show(shown);
    }
}

/// An approval card is on screen, waiting for the user.
pub fn waiting() -> bool {
    with(|c| c.shown_at.is_some()).unwrap_or(false)
}

/// The card stays where it was placed; nothing to do when Foxy moves.
pub fn set_anchor(_a: Option<Anchor>) {}

/// Deny everything still open (on quit), so the app never waits forever.
pub fn deny_all() {
    let ids = with(|c| {
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(c.hwnd, SW_HIDE);
        }
        c.shown_at = None;
        c.queue.drain_all()
    })
    .unwrap_or_default();
    for id in ids {
        ui::emit(FaceEvent::Approval { id, allow: false });
    }
}

fn decide(allow: bool) {
    let result = with(|c| {
        if !input_ready(c.shown_at, Instant::now()) {
            return None;
        }
        let id = c.queue.finish()?;
        c.hide();
        Some((id, c.show_next(overlay_hint_cached())))
    })
    .flatten();
    if let Some((id, shown)) = result {
        ui::emit(FaceEvent::Approval { id, allow });
        finish_show(shown);
    }
}

/// The watchdog found the card broken (on screen but never drawn, or gone while a request waits): answer the
/// request "deny" so the app never waits on a card nobody can see, and show the next one.
fn guard_close() {
    let result = with(|c| {
        let id = c.queue.finish()?;
        c.hide();
        Some((id, c.show_next(overlay_hint_cached())))
    })
    .flatten();
    if let Some((id, shown)) = result {
        ui::emit(FaceEvent::Approval { id, allow: false });
        finish_show(shown);
    }
}

/// Result of trying to put the next request on screen.
#[derive(Default)]
struct Shown {
    /// A card is on screen now.
    visible: bool,
    /// Requests whose card could not be laid out; they are answered "deny" so the app never waits forever.
    failed: Vec<u64>,
}

/// Follow-up outside the card's borrow: report failed requests and hide/show the speech bubble.
fn finish_show(shown: Shown) {
    for id in shown.failed {
        ui::emit(FaceEvent::Approval { id, allow: false });
    }
    bubble::set_suppressed(shown.visible);
}

/// The overlay is not borrowed while the card handles input, so we can ask it directly.
fn overlay_hint_cached() -> Option<Anchor> {
    overlay::anchor_hint()
}

impl Card {
    /// Hide the card on screen and give the foreground back to where the user was.
    fn hide(&mut self) {
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.shown_at = None;
        win::restore_foreground(self.prev_fg);
        self.hover = None;
        self.pressed = None;
    }

    /// Show the next queued request if the slot is free (a request that cannot be laid out is skipped and
    /// reported in `failed`).
    fn show_next(&mut self, anchor: Option<Anchor>) -> Shown {
        let mut shown = Shown::default();
        while let Some(&(id, _)) = self.queue.advance() {
            if self.shown_at.is_some() {
                // Already on screen (e.g. a request was queued behind it).
                shown.visible = true;
                break;
            }
            if self.present(anchor) {
                shown.visible = true;
                break;
            }
            self.queue.finish();
            shown.failed.push(id);
        }
        shown
    }

    /// Lay out, draw and show the current request, taking the foreground. False if it could not be laid out.
    fn present(&mut self, anchor: Option<Anchor>) -> bool {
        self.focus = Btn::Allow;
        self.hover = None;
        self.pressed = None;
        self.theme = theme::current();
        let mon = match anchor {
            Some(a) => Monitor::of_rect(&a.lane),
            None => Monitor::at_cursor(),
        };
        self.layout = self.make_layout(mon, anchor);
        let Some(l) = self.layout.as_ref() else { return false };
        let win_rect = l.win;
        self.render();
        let fg = win::foreground();
        if fg != self.hwnd {
            self.prev_fg = fg;
        }
        // SAFETY: our own window; shown top-most, then given the foreground so Enter/Esc reach it.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                win_rect.x,
                win_rect.y,
                win_rect.w,
                win_rect.h,
                SWP_SHOWWINDOW,
            );
        }
        win::force_foreground(self.hwnd, None);
        self.shown_at = Some(Instant::now());
        true
    }

    fn make_layout(&mut self, mon: Monitor, anchor: Option<Anchor>) -> Option<Layout> {
        let dpi = anchor.map_or(mon.dpi, |a| a.dpi);
        if self.fonts.is_none() || self.dpi != dpi || self.font_lang != win::font_key() {
            self.dpi = dpi;
            self.font_lang = win::font_key();
            self.fonts = Some(Fonts {
                title: Font::serif(15.5, 400, dpi),
                body: Font::ui(14.0, 400, dpi),
                button: Font::ui(14.0, 600, dpi),
                hint: Font::ui(12.0, 400, dpi),
            });
        }
        let fonts = self.fonts.as_ref()?;
        let px = |d: f64| win::scale(d, dpi);
        let (w, pad, m) = (px(340.0), px(16.0), px(20.0));
        let measure = Dib::new(1, 1)?;
        let text = self.queue.text();
        let body = text::wrap(measure.dc, fonts.body.0, text, w - 2 * pad);
        let title_h = {
            let _s = text::Select::font(measure.dc, fonts.title.0);
            text::line_height(measure.dc)
        };
        // 88 DIP buttons, wider when "Allow" / "Deny" need it in the interface language.
        let words = {
            let _s = text::Select::font(measure.dc, fonts.button.0);
            text::width(measure.dc, t(Msg::Allow)).max(text::width(measure.dc, t(Msg::Deny)))
        };
        let (btn_h, btn_w, gap) = (px(32.0), px(88.0).max(words + px(24.0)), px(8.0));
        let title_y = m + pad;
        let body_y = title_y + title_h + px(8.0);
        let btn_y = body_y + body.h() + px(18.0);
        let h = btn_y - m + btn_h + pad;
        let card = RectF::new(m as f32, m as f32, w as f32, h as f32);
        let allow = RectF::new((m + w - pad - btn_w) as f32, btn_y as f32, btn_w as f32, btn_h as f32);
        let deny = RectF::new(allow.x - gap as f32 - btn_w as f32, btn_y as f32, btn_w as f32, btn_h as f32);
        let (x, y) = match anchor {
            Some(a) => bubble::place_near(&a, w, h),
            None => {
                let wa = mon.work;
                (wa.x + (wa.w - w) / 2, wa.y + wa.h * 2 / 5 - h / 2)
            }
        };
        Some(Layout {
            win: Rect::new(x - m, y - m, w + 2 * m, h + 2 * m),
            card,
            radius: px(16.0) as f32,
            pad,
            title_y,
            title_h,
            body,
            body_y,
            allow,
            deny,
        })
    }

    fn render(&mut self) {
        let ok = self.draw();
        crate::guard::presented(self.hwnd, ok);
    }

    /// Draw and present the card. False when nothing could be put on screen.
    fn draw(&mut self) -> bool {
        let (Some(l), Some(fonts)) = (self.layout.as_ref(), self.fonts.as_ref()) else { return false };
        if self.dib.as_ref().is_none_or(|d| d.w != l.win.w || d.h != l.win.h) {
            self.dib = Dib::new(l.win.w, l.win.h);
        }
        let Some(dib) = self.dib.as_mut() else { return false };
        let t = self.theme;
        let (w, h) = (dib.w, dib.h);
        let one = win::scale(1.0, self.dpi) as f32;
        let px = dib.px();
        px.fill(0);
        gfx::shadow(px, w, h, l.card, l.radius, one * 4.0, one * 18.0, 0x000000, if t.dark { 0.40 } else { 0.16 });
        gfx::fill_round_rect(px, w, h, l.card, l.radius, t.surface, 1.0);
        gfx::stroke_round_rect(px, w, h, l.card, l.radius, 1.0, t.border, 1.0);
        let btn_r = one * 8.0;
        let outline = theme::mix(t.border, t.text, 0.18);
        for (b, r) in [(Btn::Allow, l.allow), (Btn::Deny, l.deny)] {
            let hot = self.hover == Some(b);
            let pressed = self.pressed == Some(b) && hot;
            if self.focus == b {
                let ring = RectF::new(r.x - 3.0 * one, r.y - 3.0 * one, r.w + 6.0 * one, r.h + 6.0 * one);
                gfx::stroke_round_rect(px, w, h, ring, btn_r + 3.0 * one, 2.0 * one, ACCENT, 0.9);
            }
            match b {
                Btn::Allow => {
                    let c = if pressed { ACCENT_PRESSED } else if hot { ACCENT_HOVER } else { ACCENT };
                    gfx::fill_round_rect(px, w, h, r, btn_r, c, 1.0);
                }
                Btn::Deny => {
                    if hot {
                        gfx::fill_round_rect(px, w, h, r, btn_r, t.raised, 1.0);
                    }
                    gfx::stroke_round_rect(px, w, h, r, btn_r, 1.0, outline, 1.0);
                }
            }
        }
        let x = l.card.x as i32 + l.pad;
        let right = (l.card.x + l.card.w) as i32 - l.pad;
        let title = RECT { left: x, top: l.title_y, right, bottom: l.title_y + l.title_h };
        let saved = dib.px().to_vec();
        text::draw_line(dib.dc, fonts.title.0, i18n::t(Msg::CardTitle), title, t.text, DT_LEFT);
        text::draw_wrapped(dib.dc, fonts.body.0, &l.body, x, l.body_y, t.secondary, usize::MAX);
        let rr = |r: RectF| RECT { left: r.x as i32, top: r.y as i32, right: (r.x + r.w) as i32, bottom: (r.y + r.h) as i32 };
        text::draw_line(dib.dc, fonts.button.0, i18n::t(Msg::Allow), rr(l.allow), ON_ACCENT, DT_CENTER);
        text::draw_line(dib.dc, fonts.button.0, i18n::t(Msg::Deny), rr(l.deny), t.text, DT_CENTER);
        let hint = RECT { left: x, top: l.allow.y as i32, right: l.deny.x as i32 - l.pad / 2, bottom: (l.allow.y + l.allow.h) as i32 };
        // The full hint when it fits, else the short one: nothing is ever cut off.
        let room = hint.right - hint.left;
        let full = i18n::t(Msg::CardHint);
        let fits = {
            let _s = text::Select::font(dib.dc, fonts.hint.0);
            text::width(dib.dc, full) <= room
        };
        text::draw_line(dib.dc, fonts.hint.0, if fits { full } else { "Enter · Esc" }, hint, t.muted, DT_LEFT);
        gfx::restore_alpha(dib.px(), &saved);
        dib.present(self.hwnd, l.win.x, l.win.y, 255)
    }

    fn hit(&self, x: i32, y: i32) -> Option<Btn> {
        let l = self.layout.as_ref()?;
        let (fx, fy) = (x as f32, y as f32);
        if l.allow.contains(fx, fy) {
            Some(Btn::Allow)
        } else if l.deny.contains(fx, fy) {
            Some(Btn::Deny)
        } else {
            None
        }
    }
}

fn client_cursor(hwnd: HWND) -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid out-pointer and our own window.
    unsafe {
        let _ = GetCursorPos(&mut p);
        let _ = ScreenToClient(hwnd, &mut p);
    }
    (p.x, p.y)
}

unsafe extern "system" fn card_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u16;
            let answer_key = vk == VK_RETURN.0 || vk == VK_SPACE.0 || vk == VK_ESCAPE.0;
            // Bit 30: the key was already down (auto-repeat, or held since before the card appeared).
            let repeat = (lp.0 >> 30) & 1 == 1;
            if answer_key && (repeat || !with(|c| input_ready(c.shown_at, Instant::now())).unwrap_or(false)) {
                // Too soon after the card appeared (or a held key): swallow it so nothing is approved by accident.
            } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                let allow = with(|c| c.focus == Btn::Allow).unwrap_or(false);
                decide(allow);
            } else if vk == VK_ESCAPE.0 {
                decide(false);
            } else if vk == VK_TAB.0 || vk == VK_LEFT.0 || vk == VK_RIGHT.0 {
                with(|c| {
                    c.focus = if c.focus == Btn::Allow { Btn::Deny } else { Btn::Allow };
                    c.render();
                });
            } else {
                // SAFETY: default handling (Alt+F4 etc.).
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = client_cursor(hwnd);
            with(|c| {
                let h = c.hit(x, y);
                if h != c.hover {
                    c.hover = h;
                    c.render();
                }
            });
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: valid struct for our own window.
            let _ = unsafe { TrackMouseEvent(&mut tme) };
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|c| {
                if c.hover.is_some() || c.pressed.is_some() {
                    c.hover = None;
                    c.pressed = None;
                    c.render();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = client_cursor(hwnd);
            with(|c| {
                // A press during the input guard never becomes a click.
                c.pressed = if input_ready(c.shown_at, Instant::now()) { c.hit(x, y) } else { None };
                if let Some(b) = c.pressed {
                    c.focus = b;
                }
                c.render();
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = client_cursor(hwnd);
            let clicked = with(|c| {
                let h = c.hit(x, y);
                let p = c.pressed.take();
                if h.is_none() || h != p {
                    c.render();
                }
                if h.is_some() && h == p { h } else { None }
            })
            .flatten();
            if let Some(b) = clicked {
                decide(b == Btn::Allow);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Alt+F4 and friends: a dismissed card is a "deny", and the window must survive for the next one.
            decide(false);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (x, y) = client_cursor(hwnd);
            let over = with(|c| c.hit(x, y).is_some()).unwrap_or(false);
            // SAFETY: stock cursors.
            unsafe {
                if let Ok(cur) = LoadCursorW(None, if over { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_request_shows_later_ones_wait() {
        let mut q = Queue::default();
        assert!(q.push(1, "one"));
        assert_eq!(q.advance().map(|r| r.0), Some(1));
        assert!(!q.push(2, "two"));
        assert!(!q.push(3, "three"));
        assert_eq!(q.advance().map(|r| r.0), Some(1), "the card on screen stays until answered");
        assert_eq!(q.text(), "one");
    }

    #[test]
    fn answering_shows_the_next_in_order() {
        let mut q = Queue::default();
        q.push(1, "one");
        q.advance();
        q.push(2, "two");
        q.push(3, "three");
        assert_eq!(q.finish(), Some(1));
        assert_eq!(q.advance().map(|r| r.0), Some(2));
        assert_eq!(q.finish(), Some(2));
        assert_eq!(q.advance().map(|r| r.0), Some(3));
        assert_eq!(q.finish(), Some(3));
        assert!(q.advance().is_none());
        assert_eq!(q.finish(), None);
        assert!(q.push(4, "four"), "slot is free again");
    }

    #[test]
    fn cancel_current_frees_the_slot_for_the_next() {
        let mut q = Queue::default();
        q.push(1, "one");
        q.advance();
        q.push(2, "two");
        assert_eq!(q.cancel(1), Cancelled::Current);
        assert_eq!(q.advance().map(|r| r.0), Some(2));
    }

    #[test]
    fn cancel_queued_drops_it_and_keeps_the_rest() {
        let mut q = Queue::default();
        q.push(1, "one");
        q.advance();
        q.push(2, "two");
        q.push(3, "three");
        assert_eq!(q.cancel(2), Cancelled::Queued);
        assert_eq!(q.cancel(2), Cancelled::Unknown);
        assert_eq!(q.cancel(99), Cancelled::Unknown);
        assert_eq!(q.finish(), Some(1));
        assert_eq!(q.advance().map(|r| r.0), Some(3));
    }

    #[test]
    fn duplicate_ids_are_ignored() {
        let mut q = Queue::default();
        assert!(q.push(1, "one"));
        assert!(!q.push(1, "again"));
        q.advance();
        assert!(!q.push(1, "again"));
        assert_eq!(q.drain_all(), vec![1]);
    }

    #[test]
    fn drain_all_returns_current_first() {
        let mut q = Queue::default();
        q.push(5, "a");
        q.advance();
        q.push(6, "b");
        q.push(7, "c");
        assert_eq!(q.drain_all(), vec![5, 6, 7]);
        assert!(q.advance().is_none());
    }

    #[test]
    fn input_guard_blocks_the_first_600ms() {
        let t = Instant::now();
        assert!(!input_ready(None, t), "no card, no answer");
        assert!(!input_ready(Some(t), t));
        assert!(!input_ready(Some(t), t + Duration::from_millis(599)));
        assert!(input_ready(Some(t), t + Duration::from_millis(600)));
        assert!(input_ready(Some(t), t + Duration::from_secs(5)));
        // A clock that appears to go backwards must not open the gate.
        assert!(!input_ready(Some(t + Duration::from_secs(1)), t));
    }
}
