//! Foxy's own popup menu, used everywhere a menu opens: the chat's mode switch, the chat's right-click, the
//! fox's right-click and the tray. It looks like the chat (Claude-desktop style): the raised surface, 8 px
//! corners, a hairline border and a soft shadow, Segoe UI Variable, a title with an optional description under
//! it, the chosen item marked in Foxy orange, a subtle hover fill. Keyboard: arrows, Home/End, Enter/Space, Esc,
//! and access letters (the first letter of an item, or the one after `&`).
//!
//! [`show`] works like `TrackPopupMenu(TPM_RETURNCMD)`: it returns the chosen id once the menu closes. The menu
//! closes on a choice, Esc, a click outside, or when it loses the focus. It opens below (or right of) its
//! anchor and flips above (or left) near the screen's edges.
//!
//! The window is created for each opening and destroyed when it closes: it is layered from birth (it draws its
//! own corners, border and shadow, so it needs no DWM backdrop) and is never restyled, never left hidden, and
//! listed with the capture shield only while it exists.

use std::cell::RefCell;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_LEFT, DT_RIGHT, DeleteObject, HFONT};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_RETURN, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW, HWND_TOPMOST, IDC_ARROW, IsWindow, KillTimer,
    LoadCursorW, MSG, PostQuitMessage, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_CHAR,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::gfx::{self, RectF};
use crate::theme::{self, Theme};
use crate::win::{self, Dib, Monitor};
use crate::{text, ui};

/// One line of a menu.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Action {
        id: usize,
        title: String,
        /// A second line in secondary text (the mode menu's "why").
        detail: Option<String>,
        /// Right-aligned hint, e.g. a shortcut.
        hint: Option<String>,
        checked: bool,
        enabled: bool,
    },
    Separator,
}

impl Item {
    pub fn new(id: usize, title: &str) -> Item {
        Item::Action { id, title: title.into(), detail: None, hint: None, checked: false, enabled: true }
    }
    pub fn detail(mut self, s: &str) -> Item {
        if let Item::Action { detail, .. } = &mut self {
            *detail = Some(s.into());
        }
        self
    }
    pub fn hint(mut self, s: &str) -> Item {
        if let Item::Action { hint, .. } = &mut self {
            *hint = (!s.is_empty()).then(|| s.into());
        }
        self
    }
    pub fn checked(mut self, on: bool) -> Item {
        if let Item::Action { checked, .. } = &mut self {
            *checked = on;
        }
        self
    }
    pub fn enabled(mut self, on: bool) -> Item {
        if let Item::Action { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }
    fn usable(&self) -> bool {
        matches!(self, Item::Action { enabled: true, .. })
    }
}

/// Where the menu opens.
#[derive(Clone, Copy, Debug)]
pub enum Place {
    /// Under a control (screen rect), left-aligned with it; above it if there is no room below.
    Below(RECT),
    /// At a point (screen), e.g. a right-click; flips left/up near the edges.
    At(POINT),
}

/// Sizes in DIP.
const PAD: f64 = 5.0;
const RADIUS: f64 = 8.0;
const ITEM_H: f64 = 32.0;
const ITEM_DETAIL_H: f64 = 50.0;
const SEP_H: f64 = 9.0;
const CHECK_W: f64 = 30.0;
const RIGHT_PAD: f64 = 14.0;
const MIN_W: f64 = 176.0;
const MAX_W: f64 = 360.0;
const GAP: f64 = 4.0;
/// The shadow's room around the card.
const SHADOW: f64 = 18.0;
const TITLE_PX: f64 = 14.0;
const DETAIL_PX: f64 = 12.0;
/// The open animation.
const IN_MS: f64 = 120.0;
const TIMER_ANIM: usize = 1;

/// The hover / keyboard-focus fill.
fn hover_fill(t: &Theme) -> u32 {
    if t.dark { 0x3B3B38 } else { 0xF0EEE6 }
}

struct Fonts {
    title: HFONT,
    title_semi: HFONT,
    detail: HFONT,
    icon: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        let face = win::ui_face();
        Fonts {
            title: text::font(face, win::scale(TITLE_PX, dpi), 400),
            title_semi: text::font(face, win::scale(TITLE_PX, dpi), 600),
            detail: text::font(face, win::scale(DETAIL_PX, dpi), 400),
            icon: text::font(win::icon_face(), win::scale(12.0, dpi), 400),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.title_semi, self.detail, self.icon] {
            // SAFETY: fonts we created and no longer select anywhere.
            let _ = unsafe { DeleteObject(f.into()) };
        }
    }
}

/// The measured menu: the card inside the window and each line's rect (window pixels).
struct Layout {
    w: i32,
    h: i32,
    card: RECT,
    rows: Vec<RECT>,
    dpi: u32,
}

struct Menu {
    hwnd: HWND,
    items: Vec<Item>,
    layout: Layout,
    theme: Theme,
    fonts: Fonts,
    focus: Option<usize>,
    /// The frame at rest (for the open animation).
    frame: Vec<u32>,
    dib: Dib,
    opened: Instant,
    /// Where the card grows from (window pixels).
    pivot: (f32, f32),
    pos: (i32, i32),
    tracking: bool,
    result: Option<usize>,
    done: bool,
}

thread_local! {
    static OPEN: RefCell<Option<Menu>> = const { RefCell::new(None) };
    /// The open menu's window (readable while the menu's state is borrowed).
    static OPEN_HWND: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// Whether `hwnd` is the open menu (windows that close when they lose activation keep open for it).
pub fn is_menu(hwnd: HWND) -> bool {
    !hwnd.0.is_null() && OPEN_HWND.with(std::cell::Cell::get) == hwnd.0 as isize
}

fn with<R>(f: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    OPEN.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// Show the menu and wait until it closes; the chosen item's id, or None.
pub fn show(owner: Option<HWND>, place: Place, items: Vec<Item>) -> Option<usize> {
    if items.iter().all(|i| !i.usable()) || OPEN.with(|s| s.borrow().is_some()) {
        return None;
    }
    let anchor = match place {
        Place::Below(r) => POINT { x: r.left, y: r.bottom },
        Place::At(p) => p,
    };
    let mon = Monitor::of_point(anchor.x, anchor.y);
    let theme = theme::current();
    let fonts = Fonts::new(mon.dpi);
    let mut layout = measure(&items, &fonts, mon.dpi);
    let (pos, below) = place_on(place, (layout.w, layout.h), win::scale(SHADOW, mon.dpi), win::scale(GAP, mon.dpi), &mon.work);
    let frame = render(&items, &mut layout, &fonts, &theme, None);
    let pivot = (
        if matches!(place, Place::At(p) if pos.0 + layout.card.left < p.x) { layout.card.right as f32 } else { layout.card.left as f32 },
        if below { layout.card.top as f32 } else { layout.card.bottom as f32 },
    );
    let cls = ui::register_class("FoxyFaceMenu", Some(menu_proc));
    // Layered from birth; owned by the window it belongs to (so it stays above it).
    let hwnd = ui::create(&cls, WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, WS_POPUP).ok()?;
    if let Some(o) = owner {
        // SAFETY: setting the owner of our own new window.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_HWNDPARENT,
                o.0 as isize,
            )
        };
    }
    let dib = Dib::new(layout.w, layout.h)?;
    let menu = Menu {
        hwnd,
        items,
        layout,
        theme,
        fonts,
        focus: None,
        frame,
        dib,
        opened: Instant::now(),
        pivot,
        pos,
        tracking: false,
        result: None,
        done: false,
    };
    OPEN.with(|s| *s.borrow_mut() = Some(menu));
    OPEN_HWND.with(|h| h.set(hwnd.0 as isize));
    // SAFETY: plain query.
    let before = unsafe { GetForegroundWindow() };
    with(|m| m.present_anim());
    // SAFETY: our own window: shown, then brought forward so it gets the keyboard; listed with the shield while
    // it exists (it is visible from here until it is destroyed).
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        win::exclude_from_capture(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        SetTimer(Some(hwnd), TIMER_ANIM, 15, None);
    }
    // A modal loop, like TrackPopupMenu's: other windows keep painting meanwhile.
    let mut msg = MSG::default();
    loop {
        if with(|m| m.done).unwrap_or(true) {
            break;
        }
        // SAFETY: a standard message loop on this thread.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            // WM_QUIT: close, and pass it on to the real loop.
            // SAFETY: re-posting the quit for the outer loop.
            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            break;
        }
        // SAFETY: as above.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let result = OPEN.with(|s| s.borrow_mut().take()).and_then(|m| m.result);
    // SAFETY: our own window (gone with it: its frame, its timer and its place in the shield list). Like a native
    // menu, it hands the keyboard back to the window that had it, unless the user went somewhere else.
    unsafe {
        if GetForegroundWindow() == hwnd && !before.0.is_null() && IsWindow(Some(before)).as_bool() {
            let _ = SetForegroundWindow(before);
        }
        OPEN_HWND.with(|h| h.set(0));
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    result
}

/// Pure: the size of every line and of the card.
fn measure(items: &[Item], fonts: &Fonts, dpi: u32) -> Layout {
    let p = |d: f64| win::scale(d, dpi);
    let dc = ScreenDc::new();
    let mut text_w = 0;
    let mut heights = Vec::new();
    for it in items {
        match it {
            Item::Action { title, detail, hint, .. } => {
                let tw = { let _s = text::Select::font(dc.0, fonts.title_semi); text::width(dc.0, title) };
                let dw = detail.as_deref().map_or(0, |d| { let _s = text::Select::font(dc.0, fonts.detail); text::width(dc.0, d) });
                let hw = hint.as_deref().map_or(0, |h| { let _s = text::Select::font(dc.0, fonts.detail); text::width(dc.0, h) + p(24.0) });
                text_w = text_w.max(tw + hw).max(dw);
                heights.push(p(if detail.is_some() { ITEM_DETAIL_H } else { ITEM_H }));
            }
            Item::Separator => heights.push(p(SEP_H)),
        }
    }
    let card_w = (text_w + p(CHECK_W) + p(RIGHT_PAD) + 2 * p(PAD)).clamp(p(MIN_W), p(MAX_W));
    let card_h = heights.iter().sum::<i32>() + 2 * p(PAD);
    let m = p(SHADOW);
    let card = RECT { left: m, top: m, right: m + card_w, bottom: m + card_h };
    let mut y = card.top + p(PAD);
    let rows = heights
        .iter()
        .map(|&h| {
            let r = RECT { left: card.left + p(PAD), top: y, right: card.right - p(PAD), bottom: y + h };
            y += h;
            r
        })
        .collect();
    Layout { w: card_w + 2 * m, h: card_h + 2 * m, card, rows, dpi }
}

struct ScreenDc(windows::Win32::Graphics::Gdi::HDC);

impl ScreenDc {
    fn new() -> ScreenDc {
        // SAFETY: a memory DC compatible with the screen, deleted on drop.
        ScreenDc(unsafe { windows::Win32::Graphics::Gdi::CreateCompatibleDC(None) })
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: our own DC.
        let _ = unsafe { windows::Win32::Graphics::Gdi::DeleteDC(self.0) };
    }
}

/// Pure: the window's top-left for a menu of `size` (shadow margin `m` included), and whether it opens below.
fn place_on(place: Place, size: (i32, i32), m: i32, gap: i32, work: &foxy_core::Rect) -> ((i32, i32), bool) {
    let (w, h) = (size.0 - 2 * m, size.1 - 2 * m);
    let (wl, wt, wr, wb) = (work.x, work.y, work.x + work.w, work.y + work.h);
    let (x, y, below) = match place {
        Place::Below(r) => {
            let below = r.bottom + gap + h <= wb || r.top - gap - h < wt;
            let y = if below { r.bottom + gap } else { r.top - gap - h };
            (r.left.min(wr - w), y, below)
        }
        Place::At(p) => {
            let x = if p.x + w > wr { p.x - w } else { p.x };
            let below = p.y + h <= wb;
            (x, if below { p.y } else { p.y - h }, below)
        }
    };
    ((x.clamp(wl, (wr - w).max(wl)) - m, y.clamp(wt, (wb - h).max(wt)) - m), below)
}

/// Draw the menu at rest (with `focus` highlighted).
fn render(items: &[Item], l: &mut Layout, fonts: &Fonts, t: &Theme, focus: Option<usize>) -> Vec<u32> {
    let Some(mut dib) = Dib::new(l.w, l.h) else { return vec![0; (l.w * l.h) as usize] };
    paint(&mut dib, items, l, fonts, t, focus);
    dib.px().to_vec()
}

fn paint(dib: &mut Dib, items: &[Item], l: &Layout, fonts: &Fonts, t: &Theme, focus: Option<usize>) {
    let p = |d: f64| win::scale(d, l.dpi);
    let (w, h) = (l.w, l.h);
    let px = dib.px();
    px.fill(0);
    let c = &l.card;
    let card = RectF::new(c.left as f32, c.top as f32, (c.right - c.left) as f32, (c.bottom - c.top) as f32);
    let radius = p(RADIUS) as f32;
    let (near, far) = if t.dark { (0.32, 0.40) } else { (0.08, 0.14) };
    gfx::shadow(px, w, h, card, radius, p(1.0) as f32, p(2.0) as f32, 0x000000, near);
    gfx::shadow(px, w, h, card, radius, p(6.0) as f32, p(16.0) as f32, 0x000000, far);
    let surface = if t.dark { t.raised } else { 0xFFFFFF };
    gfx::fill_round_rect(px, w, h, card, radius, t.border, 1.0);
    gfx::fill_round_rect(px, w, h, RectF::new(card.x + 1.0, card.y + 1.0, card.w - 2.0, card.h - 2.0), radius - 1.0, surface, 1.0);
    for (i, (it, r)) in items.iter().zip(&l.rows).enumerate() {
        match it {
            Item::Separator => {
                let y = (r.top + r.bottom) / 2;
                gfx::fill_rect(px, w, h, r.left + p(6.0), y, r.right - r.left - p(12.0), 1.max(p(1.0)), t.border);
            }
            Item::Action { enabled, .. } if focus == Some(i) && *enabled => {
                let rf = RectF::new(r.left as f32, r.top as f32 + 1.0, (r.right - r.left) as f32, (r.bottom - r.top) as f32 - 2.0);
                gfx::fill_round_rect(px, w, h, rf, p(5.0) as f32, hover_fill(t), 1.0);
            }
            _ => {}
        }
    }
    let saved = px.to_vec();
    for (it, r) in items.iter().zip(&l.rows) {
        let Item::Action { title, detail, hint, checked, enabled, .. } = it else { continue };
        let fg = if *enabled { t.text } else { t.muted };
        // Right-to-left titles mirror the row: check column on the right, text right-aligned, hint on the left.
        let rtl = text::reads_rtl(title);
        let (left, right, align, hint_align) = if rtl {
            (r.left + p(RIGHT_PAD) - p(PAD), r.right - p(CHECK_W), DT_RIGHT, DT_LEFT)
        } else {
            (r.left + p(CHECK_W), r.right - p(RIGHT_PAD) + p(PAD), DT_LEFT, DT_RIGHT)
        };
        if *checked {
            let cx = if rtl { r.right - p(CHECK_W) } else { r.left };
            let cr = RECT { left: cx, top: r.top, right: cx + p(CHECK_W), bottom: r.bottom };
            let cr = if detail.is_some() { RECT { bottom: r.top + p(30.0), top: r.top + p(4.0), ..cr } } else { cr };
            text::draw_line(dib.dc, fonts.icon, "\u{E73E}", cr, theme::ACCENT, windows::Win32::Graphics::Gdi::DT_CENTER);
        }
        let title_font = if *checked { fonts.title_semi } else { fonts.title };
        match detail {
            Some(d) => {
                let tr = RECT { left, top: r.top + p(6.0), right, bottom: r.top + p(26.0) };
                text::draw_line(dib.dc, title_font, title, tr, fg, align);
                let dr = RECT { left, top: r.top + p(25.0), right, bottom: r.top + p(43.0) };
                text::draw_line(dib.dc, fonts.detail, d, dr, if *enabled { t.secondary } else { t.muted }, align);
            }
            None => text::draw_line(dib.dc, title_font, title, RECT { left, right, ..*r }, fg, align),
        }
        if let Some(hint) = hint {
            text::draw_line(dib.dc, fonts.detail, hint, RECT { left, right, ..*r }, t.muted, hint_align);
        }
    }
    gfx::restore_alpha(dib.px(), &saved);
}

impl Menu {
    fn repaint(&mut self) {
        paint(&mut self.dib, &self.items, &self.layout, &self.fonts, &self.theme, self.focus);
        self.frame = self.dib.px().to_vec();
        self.present_anim();
    }

    /// Present the frame, growing and fading in over the first [`IN_MS`].
    fn present_anim(&mut self) -> bool {
        let t = (self.opened.elapsed().as_secs_f64() * 1000.0 / IN_MS).min(1.0);
        let e = crate::anim::EASE_OUT.ease(t);
        let (w, h) = (self.layout.w, self.layout.h);
        if t < 1.0 {
            let k = 0.96 + 0.04 * e as f32;
            gfx::scale_about(self.dib.px(), &self.frame, w, h, k, self.pivot);
        } else {
            self.dib.px().copy_from_slice(&self.frame);
        }
        let started = Instant::now();
        let _ = self.dib.present(self.hwnd, self.pos.0, self.pos.1, (255.0 * e) as u8);
        crate::perf::frame("menu", started);
        t < 1.0
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        self.layout.rows.iter().position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    fn set_focus(&mut self, f: Option<usize>) {
        if f != self.focus {
            self.focus = f;
            self.repaint();
        }
    }

    fn choose(&mut self, i: usize) {
        if let Some(Item::Action { id, enabled: true, .. }) = self.items.get(i) {
            self.result = Some(*id);
            self.done = true;
        }
    }

    fn close(&mut self) {
        self.done = true;
    }
}

/// Pure: the next usable item from `from` in `dir` (+1 / -1), wrapping around.
fn step(items: &[Item], from: Option<usize>, dir: i32) -> Option<usize> {
    let n = items.len() as i32;
    let mut i = from.map_or(if dir > 0 { -1 } else { n }, |f| f as i32);
    for _ in 0..n {
        i = (i + dir).rem_euclid(n);
        if items[i as usize].usable() {
            return Some(i as usize);
        }
    }
    None
}

/// Pure: the access letter of a title: the one after `&`, else its first letter.
fn access(title: &str) -> Option<char> {
    let mut it = title.chars();
    while let Some(c) = it.next() {
        if c == '&' {
            return it.next().map(|c| c.to_lowercase().next().unwrap_or(c));
        }
    }
    title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_lowercase().next().unwrap_or(c))
}

/// Pure: what typing `ch` does: (item to focus, choose it now?). It is chosen at once when it is the only one with
/// that letter; otherwise the focus moves to the next one.
fn by_letter(items: &[Item], from: Option<usize>, ch: char) -> Option<(usize, bool)> {
    let ch = ch.to_lowercase().next()?;
    let hits: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| matches!(it, Item::Action { title, enabled: true, .. } if access(title) == Some(ch)))
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [] => None,
        [only] => Some((*only, true)),
        _ => Some((hits.iter().copied().find(|&i| from.is_none_or(|f| i > f)).unwrap_or(hits[0]), false)),
    }
}

fn point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE: it already has the focus.
        WM_SETCURSOR => {
            // SAFETY: a system cursor.
            unsafe {
                if let Ok(c) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_TIMER if wp.0 == TIMER_ANIM => {
            if !with(Menu::present_anim).unwrap_or(false) {
                // SAFETY: our own timer.
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = point(lp);
            with(|m| {
                if !m.tracking {
                    m.tracking = true;
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    // SAFETY: valid struct for our own window.
                    let _ = unsafe { TrackMouseEvent(&mut tme) };
                }
                let row = m.row_at(x, y).filter(|&i| m.items[i].usable());
                m.set_focus(row);
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|m| {
                m.tracking = false;
                m.set_focus(None);
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            // A press in the shadow around the card is a press outside.
            let (x, y) = point(lp);
            with(|m| {
                let c = m.layout.card;
                if x < c.left || x >= c.right || y < c.top || y >= c.bottom {
                    m.close();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let (x, y) = point(lp);
            with(|m| {
                if let Some(i) = m.row_at(x, y) {
                    m.choose(i);
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            with(|m| match vk {
                v if v == VK_ESCAPE.0 => m.close(),
                v if v == VK_DOWN.0 || v == VK_TAB.0 => {
                    let f = step(&m.items, m.focus, 1);
                    m.set_focus(f);
                }
                v if v == VK_UP.0 => {
                    let f = step(&m.items, m.focus, -1);
                    m.set_focus(f);
                }
                v if v == VK_HOME.0 => {
                    let f = step(&m.items, None, 1);
                    m.set_focus(f);
                }
                v if v == VK_END.0 => {
                    let f = step(&m.items, None, -1);
                    m.set_focus(f);
                }
                v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
                    if let Some(i) = m.focus {
                        m.choose(i);
                    }
                }
                _ => {}
            });
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32).filter(|c| c.is_alphanumeric()) {
                with(|m| {
                    if let Some((i, now)) = by_letter(&m.items, m.focus, ch) {
                        m.set_focus(Some(i));
                        if now {
                            m.choose(i);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            with(Menu::close);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            with(Menu::close);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Item> {
        vec![
            Item::new(1, "Talk"),
            Item::new(2, "Settings…"),
            Item::Separator,
            Item::new(3, "Stop").enabled(false),
            Item::new(4, "S&quit"),
        ]
    }

    #[test]
    fn arrows_skip_separators_and_disabled_items_and_wrap() {
        let it = items();
        assert_eq!(step(&it, None, 1), Some(0));
        assert_eq!(step(&it, Some(1), 1), Some(4), "over the separator and the disabled Stop");
        assert_eq!(step(&it, Some(4), 1), Some(0), "wraps");
        assert_eq!(step(&it, None, -1), Some(4));
        assert_eq!(step(&[Item::Separator], None, 1), None);
    }

    #[test]
    fn access_letters_choose_or_cycle() {
        assert_eq!(access("S&quit"), Some('q'));
        assert_eq!(access("Talk"), Some('t'));
        assert_eq!(access("« Hey »"), Some('h'));
        let it = items();
        assert_eq!(by_letter(&it, None, 'T'), Some((0, true)), "only one: chosen");
        assert_eq!(by_letter(&it, None, 'q'), Some((4, true)));
        assert_eq!(by_letter(&it, None, 'x'), None);
        let two = vec![Item::new(1, "Save"), Item::new(2, "Send")];
        assert_eq!(by_letter(&two, None, 's'), Some((0, false)), "two: focus moves, nothing chosen");
        assert_eq!(by_letter(&two, Some(0), 's'), Some((1, false)));
        assert_eq!(by_letter(&two, Some(1), 's'), Some((0, false)));
    }

    #[test]
    fn it_opens_below_and_flips_near_the_edges() {
        let work = foxy_core::Rect::new(0, 0, 1920, 1040);
        let (m, g) = (18, 4);
        let size = (200 + 2 * m, 150 + 2 * m);
        let under = RECT { left: 100, top: 100, right: 180, bottom: 130 };
        assert_eq!(place_on(Place::Below(under), size, m, g, &work), ((100 - m, 134 - m), true));
        let low = RECT { left: 100, top: 950, right: 180, bottom: 980 };
        assert_eq!(place_on(Place::Below(low), size, m, g, &work), ((100 - m, 950 - 4 - 150 - m), false), "flips above");
        let right = RECT { left: 1850, top: 100, right: 1900, bottom: 130 };
        assert_eq!(place_on(Place::Below(right), size, m, g, &work).0.0, 1920 - 200 - m, "kept on screen");
        assert_eq!(place_on(Place::At(POINT { x: 1900, y: 1000 }), size, m, g, &work), ((1700 - m, 850 - m), false), "left and up");
        assert_eq!(place_on(Place::At(POINT { x: 10, y: 10 }), size, m, g, &work), ((10 - m, 10 - m), true));
    }

    /// Offscreen pictures of the menus, both themes, 100/150/200 %: `FOXY_MENU_GALLERY=<dir> cargo test -p
    /// foxy-face menu::tests::gallery -- --ignored`.
    #[test]
    #[ignore]
    fn gallery() {
        let Ok(dir) = std::env::var("FOXY_MENU_GALLERY") else { return };
        let mode = vec![
            Item::new(1, "Ask first").detail("Uses your settings: asks before anything risky").checked(true),
            Item::new(2, "Background").detail("His own pointer: you keep working"),
            Item::new(3, "Drive").detail("He drives your mouse; touch it to stop him"),
            Item::new(4, "Guide").detail("He shows the way, you click"),
        ];
        let fox = vec![
            Item::new(1, "Talk"),
            Item::new(2, "Settings…"),
            Item::new(3, "Hide for 1 hour"),
            Item::new(4, "Stop"),
            Item::Separator,
            Item::new(5, "Quit"),
        ];
        let de = vec![
            Item::new(1, "Chat öffnen").hint("Win+Shift+F"),
            Item::new(2, "Einstellungen…"),
            Item::new(3, "Stopp").enabled(false),
            Item::Separator,
            Item::new(4, "Foxy beenden"),
        ];
        let ar = vec![Item::new(1, "تحدّث").checked(true), Item::new(2, "الإعدادات…").hint("Ctrl+,"), Item::Separator, Item::new(3, "إنهاء")];
        for dpi in [96u32, 144, 192] {
            for (tname, t) in [("dark", theme::DARK), ("light", theme::LIGHT)] {
                for (name, items, focus) in [("mode", &mode, Some(1)), ("fox", &fox, Some(0)), ("tray-de", &de, Some(1)), ("ar", &ar, None)] {
                    let fonts = Fonts::new(dpi);
                    let mut l = measure(items, &fonts, dpi);
                    let px = render(items, &mut l, &fonts, &t, focus);
                    // Over a plain desktop of the theme's colour, as a BMP.
                    let bg = if t.dark { 0x1C1C1A } else { 0xE8E6E0 };
                    let out: Vec<u32> = px.iter().map(|&p| gfx::over(0xFF00_0000 | bg, p, 256)).collect();
                    let mut f = Vec::new();
                    f.extend_from_slice(b"BM");
                    f.extend_from_slice(&((54 + out.len() * 4) as u32).to_le_bytes());
                    f.extend_from_slice(&[0; 4]);
                    f.extend_from_slice(&54u32.to_le_bytes());
                    f.extend_from_slice(&40u32.to_le_bytes());
                    f.extend_from_slice(&l.w.to_le_bytes());
                    f.extend_from_slice(&(-l.h).to_le_bytes());
                    f.extend_from_slice(&1u16.to_le_bytes());
                    f.extend_from_slice(&32u16.to_le_bytes());
                    f.extend_from_slice(&[0; 24]);
                    for p in &out {
                        f.extend_from_slice(&p.to_le_bytes());
                    }
                    std::fs::write(format!("{dir}/{dpi}-{tname}-{name}.bmp"), f).unwrap();
                }
            }
        }
    }
}
