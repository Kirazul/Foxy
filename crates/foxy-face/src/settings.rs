//! The Settings window: model provider (the Claude API or any OpenAI-compatible endpoint), API key, model with
//! auto-detected pick list, thinking effort, offline voice and its shortcut, fox size, theme, hotkey and full
//! access.
//!
//! Same look as the chat: Claude-desktop neutrals, Foxy orange as the only accent, one DIB painted per frame
//! and real `EDIT` children for text (IME, clipboard, undo). A normal top-level window: drag it by the title,
//! close it with ×, Esc or Cancel. Saved keys never reach this window; it only knows whether one exists.
//!
//! The first half of this file is a small form kit (painted [`Item`]s plus EDIT plumbing in [`Chrome`]) that
//! the welcome window reuses.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::LocalKey;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateSolidBrush, DRAW_TEXT_FORMAT, DT_CENTER, DT_LEFT, DT_RIGHT, DeleteObject, HBRUSH, HDC, HFONT,
    InvalidateRect, SRCCOPY, ScreenToClient, SetBkColor, SetTextColor,
};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETCUEBANNER, EM_SETMARGINS, EM_SETPASSWORDCHAR, EM_SETSEL};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DestroyIcon, DestroyWindow, EC_LEFTMARGIN, EC_RIGHTMARGIN, ES_AUTOHSCROLL,
    ES_PASSWORD, GWLP_WNDPROC, GetClientRect, GetCursorPos, GetParent, GetWindowTextLengthW, GetWindowTextW, HICON,
    HMENU, HTCAPTION, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IsWindowVisible, LoadCursorW, SM_CXICON, SM_CXSMICON,
    HWND_TOPMOST, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetCursor, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_STYLE, WM_APP, WM_SETFONT, WM_SETICON, WNDPROC, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_POPUP, WS_TABSTOP,
};
use windows::core::PCWSTR;

use foxy_core::i18n::{self, Lang, Msg, t, tf};

use crate::assets::{self, Image};
use crate::connect::{CHot, Connect, TIMER as CONNECT_TIMER};
use crate::gfx::{self, RectF};
use crate::theme::{self, ACCENT, ACCENT_HOVER, ACCENT_PRESSED, DANGER, ON_ACCENT, Theme};
use crate::win::{self, Dib, Font, Monitor};
use crate::hotkey::Which;
use crate::{FaceEvent, FoxSize, ModelList, Secret, Settings, VoiceEngine, hotkey, ui};

// ---------------------------------------------------------------------------------------------------------------
// Presets (pure)
// ---------------------------------------------------------------------------------------------------------------

/// The Claude API (native Messages API, `x-api-key` auth) rather than an OpenAI-compatible endpoint.
pub(crate) fn is_claude(base: &str) -> bool {
    base.to_ascii_lowercase().contains("api.anthropic.com")
}

const EFFORTS: [&str; 3] = ["low", "medium", "high"];

/// The effort used when FOXY_REASONING is not set (see foxy-brain): medium for Claude, low elsewhere.
pub(crate) fn effort_index(effort: &str, base: &str) -> usize {
    let e = if effort.trim().is_empty() { if is_claude(base) { "medium" } else { "low" } } else { effort.trim() };
    EFFORTS.iter().position(|x| x.eq_ignore_ascii_case(e)).unwrap_or(1)
}

const SIZES: [FoxSize; 3] = [FoxSize::Small, FoxSize::Medium, FoxSize::Large];
const THEMES: [&str; 3] = ["system", "dark", "light"];

fn theme_index(theme: &str) -> usize {
    THEMES.iter().position(|t| t.eq_ignore_ascii_case(theme.trim())).unwrap_or(0)
}

/// The palette for a theme choice ("system" follows Windows).
pub(crate) fn theme_for(choice: &str) -> Theme {
    match theme_index(choice) {
        1 => theme::DARK,
        2 => theme::LIGHT,
        _ if win::apps_light_theme() => theme::LIGHT,
        _ => theme::DARK,
    }
}

/// The key name used in a hotkey spec, for the keys [`hotkey::parse`] understands.
pub(crate) fn key_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk)?.to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x20 => "Space".into(),
        0x09 => "Tab".into(),
        0xC0 => "`".into(),
        0x13 => "Pause".into(),
        0x2D => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        _ => return None,
    })
}

/// Modifier labels in the canonical order.
pub(crate) fn mods_label(ctrl: bool, alt: bool, shift: bool, win: bool) -> String {
    [(ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift"), (win, "Win")]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join("+")
}

/// Why `voice` can't be the voice shortcut next to Foxy's `main` hotkey (both are labels or specs), if it can't.
pub(crate) fn voice_hotkey_problem(main: &str, voice: &str) -> Option<&'static str> {
    hotkey::same(main, voice).then(|| t(Msg::HotkeyClashMain))
}

/// The offline engine's state as Settings › Voice shows it, and how it reads.
pub(crate) fn engine_line(e: VoiceEngine) -> (String, Tone) {
    match e {
        VoiceEngine::Ready => (t(Msg::EngineReady).into(), Tone::Ok),
        VoiceEngine::NotDownloaded { mb } => (tf(Msg::EngineNotDownloaded, &[("mb", &mb)]), Tone::Muted),
        VoiceEngine::Downloading { percent } => (tf(Msg::EngineDownloading, &[("percent", &percent)]), Tone::Ok),
        VoiceEngine::Unknown => (t(Msg::Checking).into(), Tone::Muted),
    }
}

/// A recorded key combination as a hotkey label ("Ctrl+Alt+F"), or why it can't be one.
pub(crate) fn recorded_hotkey(ctrl: bool, alt: bool, shift: bool, win: bool, vk: u32) -> Result<String, &'static str> {
    if !(ctrl || alt || win) {
        return Err(t(Msg::HotkeyNeedsModifier));
    }
    let key = key_name(vk).ok_or_else(|| t(Msg::HotkeyNeedsKey))?;
    let mods = mods_label(ctrl, alt, shift, win);
    let (m, k) = hotkey::parse(&format!("{mods}+{key}")).ok_or_else(|| t(Msg::HotkeyUnusable))?;
    Ok(hotkey::label(m, k))
}

static PROBES: AtomicU32 = AtomicU32::new(1);

/// A fresh id for [`FaceEvent::ProbeModels`], unique across the Settings and welcome windows.
pub(crate) fn next_probe() -> u32 {
    PROBES.fetch_add(1, Ordering::Relaxed)
}

/// The status line for a model list: "✓ 14 models · 230 ms", "no models listed", or the error.
pub(crate) fn models_note(list: &ModelList) -> (String, Tone) {
    match &list.models {
        Ok(m) if m.is_empty() => (tf(Msg::ConnectedNoList, &[("ms", &list.ms)]), Tone::Ok),
        Ok(m) if m.len() == 1 => (tf(Msg::ConnectedOne, &[("ms", &list.ms)]), Tone::Ok),
        Ok(m) => (tf(Msg::ConnectedMany, &[("n", &m.len()), ("ms", &list.ms)]), Tone::Ok),
        Err(e) => (e.clone(), Tone::Bad),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Form kit
// ---------------------------------------------------------------------------------------------------------------

/// Relative luminance (0..1) of 0xRRGGBB, as WCAG defines it.
fn luminance(rgb: u32) -> f32 {
    let ch = |s: u32| {
        let c = ((rgb >> s) & 0xFF) as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
}

/// A badge's fill, letter colour and whether it needs a hairline ring: the brand colour with white or near-black
/// letters (whichever reads better), and a ring when the fill would melt into the window (a black badge on the
/// dark theme).
pub(crate) fn badge_colors(color: u32, t: &Theme) -> (u32, u32, bool) {
    let contrast = |a: f32, b: f32| (a.max(b) + 0.05) / (a.min(b) + 0.05);
    let l = luminance(color);
    // White on brand colours (bold letters stay readable from 2.4:1), dark only on light ones like yellow.
    let ink = if contrast(l, 1.0) >= 2.4 { 0xFFFFFF } else { 0x141413 };
    let ring = contrast(l, luminance(t.surface)) < 1.6;
    let fill = if ring { theme::mix(color, t.text, 0.12) } else { color };
    (fill, ink, ring)
}

/// Orange for text and small marks: a little deeper than the accent so it stays readable on light surfaces.
pub(crate) const ACCENT_TEXT: u32 = ACCENT_PRESSED;

/// Text styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum F {
    Ui,
    Semi,
    Label,
    Small,
    Title,
    Hero,
}

pub(crate) struct Fonts {
    ui: Font,
    semi: Font,
    label: Font,
    small: Font,
    title: Font,
    hero: Font,
    icons: Font,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        Fonts {
            ui: Font::ui(14.0, 400, dpi),
            semi: Font::ui(13.0, 600, dpi),
            label: Font::ui(13.0, 400, dpi),
            small: Font::ui(12.0, 400, dpi),
            title: Font::ui(16.0, 600, dpi),
            hero: Font::serif(24.0, 400, dpi),
            icons: Font::icons(14.0, dpi),
        }
    }

    fn get(&self, f: F) -> HFONT {
        match f {
            F::Ui => self.ui.0,
            F::Semi => self.semi.0,
            F::Label => self.label.0,
            F::Small => self.small.0,
            F::Title => self.title.0,
            F::Hero => self.hero.0,
        }
    }
}

/// How a status line reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Muted,
    Ok,
    Bad,
}

impl Tone {
    pub(crate) fn color(self, t: &Theme) -> u32 {
        match self {
            Tone::Muted => t.muted,
            Tone::Ok => t.secondary,
            Tone::Bad => DANGER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Btn {
    Primary,
    Secondary,
    Link,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Glyph {
    Close,
    Chevron,
    Word(&'static str),
    /// A glyph of the system icon font (back arrow, trash…).
    Icon(&'static str),
}

/// One painted thing. `H` is the window's "hot spot" type (what a click means).
pub(crate) enum Item<H> {
    /// One line, vertically centred in `r`, ellipsised.
    Text { r: RECT, s: String, font: F, color: u32, align: DRAW_TEXT_FORMAT },
    /// A wrapped paragraph from the top of `r`.
    Para { r: RECT, s: String, font: F, color: u32 },
    /// A wrapped paragraph from the top of `r`, each line centred.
    Center { r: RECT, s: String, font: F, color: u32 },
    /// A 1 px hairline across `r` (its top row).
    Rule { r: RECT },
    /// A raised rounded box.
    Panel { r: RECT },
    /// A segment of a segmented control (draw a [`Item::Panel`] behind them).
    Segment { r: RECT, s: String, on: bool, hot: H },
    /// A pill choice.
    Chip { r: RECT, s: String, on: bool, hot: H },
    /// A text box around EDIT child `edit`, with an optional button at its right end.
    Field { r: RECT, edit: usize, button: Option<(Glyph, H)> },
    /// A painted box that acts like a field (the hotkey recorder).
    Pick { r: RECT, s: String, active: bool, hot: H },
    /// An on/off switch at the right end of `r`; the whole row is clickable.
    Toggle { r: RECT, on: bool, hot: H },
    Button { r: RECT, s: String, style: Btn, enabled: bool, hot: H },
    Icon { r: RECT, glyph: Glyph, hot: H },
    /// Image `slot` of the images passed to [`Chrome::paint`].
    Image { x: i32, y: i32, slot: usize },
    /// Step dots: `n` dots, `on` highlighted.
    Dots { r: RECT, n: usize, on: usize },
    /// A clickable row of a list (hover and selection backgrounds; its contents are separate items). `last`: the
    /// list's last row is on screen.
    Row { r: RECT, on: bool, last: bool, hot: H },
    /// A provider badge: `mark` on a rounded square of `color`, kept readable on both themes.
    Badge { r: RECT, mark: &'static str, color: u32, logo: &'static str },
    /// A scroll bar thumb.
    Thumb { r: RECT },
    /// A flat area in the surface colour: covers what scrolled under the title or the footer, and takes clicks.
    Fill { r: RECT },
    /// A 0–100 slider across `r`; drag or click it.
    Slider { r: RECT, value: u8, hot: H },
    /// A progress bar, `pct` 0–100.
    Progress { r: RECT, pct: u8 },
    /// A drop-down list of rows starting at row `first`; painted on top of everything before it.
    List { r: RECT, rows: Vec<String>, sel: Option<usize>, first: usize, row_h: i32, empty: String, hot: fn(usize) -> H },
}

fn rf(r: RECT) -> RectF {
    RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

pub(crate) fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub(crate) fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT { left: l, top: t, right: r, bottom: b }
}

/// Edit colours for WM_CTLCOLOREDIT: (text, background, brush).
pub(crate) type Colors = (u32, u32, isize);

/// Sent by a form EDIT to its parent for Enter, Esc, Tab, Up and Down (wParam = virtual key, lParam = the EDIT).
/// The parent returns 1 when it handled the key.
pub(crate) const WM_FORM_KEY: u32 = WM_APP + 40;
/// First control id of form EDITs (edit `i` has id `EDIT_ID + i`).
pub(crate) const EDIT_ID: usize = 100;

thread_local! {
    /// The EDIT class's own window procedure (the same for every EDIT).
    static EDIT_PROC: Cell<isize> = const { Cell::new(0) };
    /// True while the code (not the user) changes an EDIT's text.
    static PROGRAMMATIC: Cell<bool> = const { Cell::new(false) };
}

/// The plumbing a form window needs: the window, its EDIT children, fonts, theme and icons.
pub(crate) struct Chrome {
    pub hwnd: HWND,
    pub edits: Vec<HWND>,
    pub dpi: u32,
    pub theme: Theme,
    fonts: Option<Fonts>,
    /// The language the fonts were made for (it picks the face).
    font_lang: Lang,
    brush: HBRUSH,
    colors: &'static LocalKey<Cell<Colors>>,
    icons: [HICON; 2],
    tracking: bool,
}

impl Chrome {
    /// Create a hidden top-level window with one EDIT per entry of `passwords` (true = masked).
    pub fn new(
        class: &'static str,
        title: &str,
        proc: WNDPROC,
        passwords: &[bool],
        colors: &'static LocalKey<Cell<Colors>>,
    ) -> anyhow::Result<Chrome> {
        Chrome::build(class, title, proc, passwords, colors, None)
    }

    /// [`Chrome::new`] as a hidden page inside `parent` (Settings inside the chat).
    pub fn new_child(
        class: &'static str,
        title: &str,
        proc: WNDPROC,
        passwords: &[bool],
        colors: &'static LocalKey<Cell<Colors>>,
        parent: HWND,
    ) -> anyhow::Result<Chrome> {
        Chrome::build(class, title, proc, passwords, colors, Some(parent))
    }

    fn build(
        class: &'static str,
        title: &str,
        proc: WNDPROC,
        passwords: &[bool],
        colors: &'static LocalKey<Cell<Colors>>,
        parent: Option<HWND>,
    ) -> anyhow::Result<Chrome> {
        let cls = ui::register_class(class, proc);
        let hwnd = match parent {
            // SAFETY: a child of our own window, created hidden.
            Some(parent) => unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls.as_ptr()),
                    PCWSTR::null(),
                    WS_CHILD | WS_CLIPCHILDREN,
                    0,
                    0,
                    1,
                    1,
                    Some(parent),
                    None,
                    Some(win::hinstance()),
                    None,
                )
            }?,
            None => ui::create(&cls, WS_EX_APPWINDOW, WS_POPUP | WS_CLIPCHILDREN)?,
        };
        let t = win::wide(title);
        // SAFETY: our own window; t is null-terminated.
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(t.as_ptr()));
        }
        let edit_cls = win::wide("EDIT");
        let mut edits = Vec::new();
        for (i, &pw) in passwords.iter().enumerate() {
            let mut style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
            if pw {
                style |= WINDOW_STYLE(ES_PASSWORD as u32);
            }
            // SAFETY: a child EDIT of our window; its proc is subclassed below and restored in `destroy`.
            let edit = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(edit_cls.as_ptr()),
                    PCWSTR::null(),
                    style,
                    0,
                    0,
                    10,
                    10,
                    Some(hwnd),
                    Some(HMENU((EDIT_ID + i) as _)),
                    Some(win::hinstance()),
                    None,
                )
            }?;
            // SAFETY: replacing the EDIT's proc with ours; the class proc is kept and called for everything else.
            let orig = unsafe { SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as isize) };
            EDIT_PROC.with(|p| p.set(orig));
            edits.push(edit);
        }
        if parent.is_none() {
            win::exclude_from_capture(hwnd);
            win::dwm_round(hwnd, false);
        }
        let mut c = Chrome {
            hwnd,
            edits,
            dpi: 0,
            theme: theme::DARK,
            fonts: None,
            font_lang: Lang::Auto,
            brush: HBRUSH::default(),
            colors,
            icons: [HICON::default(); 2],
            tracking: false,
        };
        if parent.is_none() {
            c.set_icons();
        }
        c.apply_theme(theme::current());
        c.apply_dpi(Monitor::at_cursor().dpi);
        Ok(c)
    }

    /// Foxy's head as the taskbar and Alt+Tab icon.
    fn set_icons(&mut self) {
        // SAFETY: plain metric queries.
        let (big, small) = unsafe {
            let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem();
            (GetSystemMetricsForDpi(SM_CXICON, dpi).max(32), GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16))
        };
        for (i, (size, which)) in [(big, ICON_BIG), (small, ICON_SMALL)].into_iter().enumerate() {
            if let Some(icon) = assets::icon(size).and_then(|img| crate::cursor::make_icon(&img, None)) {
                // SAFETY: the window keeps using the icon; we own it and destroy it in `destroy`.
                unsafe { SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(icon.0 as isize))) };
                self.icons[i] = icon;
            }
        }
    }

    /// Restore the EDITs' own proc, destroy the window, free the brush and icons.
    pub fn destroy(&mut self) {
        // SAFETY: our own windows and GDI objects, each released once.
        unsafe {
            let orig = EDIT_PROC.with(Cell::get);
            for &e in &self.edits {
                if orig != 0 {
                    SetWindowLongPtrW(e, GWLP_WNDPROC, orig);
                }
            }
            let _ = DestroyWindow(self.hwnd);
            if !self.brush.is_invalid() {
                let _ = DeleteObject(self.brush.into());
            }
            for icon in self.icons {
                if !icon.is_invalid() {
                    let _ = DestroyIcon(icon);
                }
            }
        }
        self.icons = [HICON::default(); 2];
        self.brush = HBRUSH::default();
    }

    pub fn apply_theme(&mut self, t: Theme) {
        if self.theme == t && !self.brush.is_invalid() {
            return;
        }
        self.theme = t;
        // SAFETY: replace our brush; the old one is not selected anywhere.
        unsafe {
            if !self.brush.is_invalid() {
                let _ = DeleteObject(self.brush.into());
            }
            self.brush = CreateSolidBrush(win::rgb(t.raised));
        }
        self.colors.with(|c| c.set((t.text, t.raised, self.brush.0 as isize)));
        win::dwm_dark(self.hwnd, t.dark);
        win::dwm_border(self.hwnd, t.border);
        for &e in &self.edits {
            // SAFETY: repaint our own child in the new colours.
            unsafe {
                let _ = InvalidateRect(Some(e), None, true);
            }
        }
        self.invalidate();
    }

    pub fn apply_dpi(&mut self, dpi: u32) {
        if dpi == self.dpi && self.fonts.is_some() && self.font_lang == win::font_key() {
            return;
        }
        self.dpi = dpi;
        self.font_lang = win::font_key();
        let fonts = Fonts::new(dpi);
        for &e in &self.edits {
            // SAFETY: the font outlives the EDITs' use of it: it stays in self.fonts until replaced, after the
            // new one is set.
            unsafe {
                SendMessageW(e, WM_SETFONT, Some(WPARAM(fonts.ui.0.0 as usize)), Some(LPARAM(1)));
                SendMessageW(e, EM_SETMARGINS, Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)), Some(LPARAM(0)));
            }
        }
        self.fonts = Some(fonts);
    }

    /// The interface language changed: the title (taskbar, Alt+Tab) and the fonts follow.
    pub fn relanguage(&mut self, title: &str) {
        let w = win::wide(title);
        // SAFETY: our own window; w is null-terminated.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(w.as_ptr()));
        }
        if self.dpi != 0 {
            self.apply_dpi(self.dpi);
        }
        self.invalidate();
    }

    pub fn px(&self, dip: f64) -> i32 {
        win::scale(dip, self.dpi)
    }

    pub fn client(&self) -> (i32, i32) {
        let mut rc = RECT::default();
        // SAFETY: valid out-pointer, our own window.
        let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
        (rc.right, rc.bottom)
    }

    /// Show the window centred on the monitor under the cursor, `size` in DIP.
    pub fn show_centered(&mut self, size: (f64, f64)) {
        let mon = Monitor::at_cursor();
        self.apply_dpi(mon.dpi);
        let place = |c: &Chrome, flags| {
            let (w, h) = (c.px(size.0).min(mon.work.w), c.px(size.1).min(mon.work.h));
            let (x, y) = (mon.work.x + (mon.work.w - w) / 2, mon.work.y + (mon.work.h - h) / 2);
            // SAFETY: our own window. Topmost, like the chat, so Settings and the welcome never open behind it.
            unsafe {
                let _ = SetWindowPos(c.hwnd, Some(HWND_TOPMOST), x, y, w, h, flags);
            }
        };
        crate::guard::showing(self.hwnd);
        place(self, SWP_SHOWWINDOW);
        // Moving to another monitor may change the DPI under us: fix fonts and size once more.
        // SAFETY: plain query on our own window.
        let real = unsafe { GetDpiForWindow(self.hwnd) };
        if real != 0 && real != self.dpi {
            self.apply_dpi(real);
            place(self, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.invalidate();
    }

    /// WM_DPICHANGED: new fonts and the size Windows suggests.
    pub fn dpi_changed(&mut self, wp: WPARAM, lp: LPARAM) {
        self.apply_dpi((wp.0 & 0xFFFF) as u32);
        if lp.0 != 0 {
            // SAFETY: for WM_DPICHANGED, lParam points to the suggested window RECT.
            let r = unsafe { *(lp.0 as *const RECT) };
            // SAFETY: our own window.
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        self.invalidate();
    }

    pub fn invalidate(&self) {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn text_w(&self, f: F, s: &str) -> i32 {
        let Some(fonts) = self.fonts.as_ref() else { return 0 };
        let Some(d) = Dib::new(1, 1) else { return 0 };
        let _s = crate::text::Select::font(d.dc, fonts.get(f));
        crate::text::width(d.dc, s)
    }

    /// Height of `s` wrapped at `w` pixels in style `f` (at least one line).
    pub fn para_h(&self, f: F, s: &str, w: i32) -> i32 {
        let Some(fonts) = self.fonts.as_ref() else { return self.px(20.0) };
        let Some(d) = Dib::new(1, 1) else { return self.px(20.0) };
        crate::text::wrap(d.dc, fonts.get(f), s, w.max(1)).h()
    }

    fn line_h(&self, f: F) -> i32 {
        let Some(fonts) = self.fonts.as_ref() else { return self.px(20.0) };
        let Some(d) = Dib::new(1, 1) else { return self.px(20.0) };
        let _s = crate::text::Select::font(d.dc, fonts.get(f));
        crate::text::line_height(d.dc)
    }

    /// A row of chips from `x` at `y`, each as wide as its text.
    pub fn chips<H: Copy>(&self, x: i32, y: i32, names: &[&str], on: usize, hot: impl Fn(usize) -> H) -> Vec<Item<H>> {
        let (h, gap, pad) = (self.px(32.0), self.px(6.0), self.px(26.0));
        let mut left = x;
        names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let r = rect(left, y, left + self.text_w(F::Label, n) + pad, y + h);
                left = r.right + gap;
                Item::Chip { r, s: n.to_string(), on: i == on, hot: hot(i) }
            })
            .collect()
    }

    /// The EDIT's rectangle and the button's rectangle inside a field.
    fn field_parts(&self, r: RECT, button: Option<Glyph>) -> (RECT, Option<RECT>) {
        let pad = self.px(12.0);
        let bw = match button {
            None => 0,
            Some(Glyph::Word(s)) => self.text_w(F::Label, s) + self.px(20.0),
            Some(_) => self.px(36.0),
        };
        let b = (bw > 0).then(|| rect(r.right - bw - self.px(2.0), r.top + self.px(2.0), r.right - self.px(2.0), r.bottom - self.px(2.0)));
        let lh = self.line_h(F::Ui);
        let cy = (r.top + r.bottom) / 2;
        let right = if bw > 0 { r.right - bw - self.px(4.0) } else { r.right - pad };
        (rect(r.left + pad, cy - lh / 2, right.max(r.left + pad + 10), cy - lh / 2 + lh), b)
    }

    /// Place and show the EDITs that have a [`Item::Field`]; hide the rest and any for which `hide(i)` is true.
    pub fn sync_edits<H>(&self, items: &[Item<H>], hide: impl Fn(usize) -> bool) {
        for (i, &e) in self.edits.iter().enumerate() {
            let field = items.iter().find_map(|it| match it {
                Item::Field { r, edit, button } if *edit == i => Some((*r, button.as_ref().map(|b| b.0))),
                _ => None,
            });
            // SAFETY: positioning and showing our own children.
            unsafe {
                match field {
                    Some((r, b)) if !hide(i) => {
                        let (er, _) = self.field_parts(r, b);
                        let _ = SetWindowPos(e, None, er.left, er.top, er.right - er.left, er.bottom - er.top, SWP_NOACTIVATE | SWP_NOZORDER);
                        let _ = ShowWindow(e, SW_SHOWNA);
                    }
                    _ => {
                        let _ = ShowWindow(e, SW_HIDE);
                    }
                }
            }
        }
    }

    /// What is under (x, y), last painted first.
    pub fn hit<H: Copy>(&self, items: &[Item<H>], x: i32, y: i32) -> Option<H> {
        for it in items.iter().rev() {
            match it {
                // What scrolled under the title or footer can't be clicked there.
                Item::Fill { r } if inside(r, x, y) => return None,
                Item::Slider { r, hot, .. } if inside(r, x, y) => return Some(*hot),
                Item::List { r, rows, first, row_h, hot, .. } => {
                    if inside(r, x, y) {
                        let i = first + ((y - r.top - self.px(4.0)).max(0) / (*row_h).max(1)) as usize;
                        return (i < rows.len()).then(|| hot(i));
                    }
                }
                Item::Segment { r, hot, .. }
                | Item::Row { r, hot, .. }
                | Item::Chip { r, hot, .. }
                | Item::Pick { r, hot, .. }
                | Item::Toggle { r, hot, .. }
                | Item::Icon { r, hot, .. } => {
                    if inside(r, x, y) {
                        return Some(*hot);
                    }
                }
                Item::Button { r, hot, enabled, .. } => {
                    if *enabled && inside(r, x, y) {
                        return Some(*hot);
                    }
                }
                Item::Field { r, button: Some((g, hot)), .. } => {
                    if let (_, Some(b)) = self.field_parts(*r, Some(*g))
                        && inside(&b, x, y)
                    {
                        return Some(*hot);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The EDIT of the field under (x, y), if any (clicks on a field's padding focus its EDIT).
    pub fn field_at<H>(&self, items: &[Item<H>], x: i32, y: i32) -> Option<usize> {
        items.iter().rev().find_map(|it| match it {
            Item::Field { r, edit, .. } if inside(r, x, y) => Some(*edit),
            _ => None,
        })
    }

    /// True when (x, y) is on an open list.
    pub fn on_list<H>(&self, items: &[Item<H>], x: i32, y: i32) -> bool {
        items.iter().any(|it| matches!(it, Item::List { r, .. } if inside(r, x, y)))
    }

    /// Paint every item into one DIB and copy it to the window.
    pub fn paint<H: Copy + PartialEq>(
        &self,
        dc: HDC,
        items: &[Item<H>],
        hover: Option<H>,
        pressed: Option<H>,
        focus: Option<usize>,
        images: &[Image],
    ) -> bool {
        let (w, h) = self.client();
        let (Some(fonts), Some(mut dib)) = (self.fonts.as_ref(), Dib::new(w, h)) else { return false };
        let t = self.theme;
        let p = |d: f64| self.px(d) as f32;
        gfx::clear(dib.px(), t.surface);
        for it in items {
            let (bw, bh, dcm) = (dib.w, dib.h, dib.dc);
            match it {
                Item::Text { r, s, font, color, align } => {
                    crate::text::draw_line(dcm, fonts.get(*font), s, *r, *color, *align);
                }
                Item::Para { r, s, font, color } => {
                    let wr = crate::text::wrap(dcm, fonts.get(*font), s, (r.right - r.left).max(1));
                    crate::text::draw_wrapped(dcm, fonts.get(*font), &wr, r.left, r.top, *color, usize::MAX);
                }
                Item::Center { r, s, font, color } => {
                    let wr = crate::text::wrap(dcm, fonts.get(*font), s, (r.right - r.left).max(1));
                    for (i, line) in wr.lines.iter().enumerate() {
                        let top = r.top + i as i32 * wr.line_h;
                        crate::text::draw_line(dcm, fonts.get(*font), line, rect(r.left, top, r.right, top + wr.line_h), *color, DT_CENTER);
                    }
                }
                Item::Rule { r } => gfx::fill_rect(dib.px(), bw, bh, r.left, r.top, r.right - r.left, 1, t.border),
                Item::Fill { r } => gfx::fill_rect(dib.px(), bw, bh, r.left, r.top, r.right - r.left, r.bottom - r.top, t.surface),
                Item::Slider { r, value, hot } => {
                    let px = dib.px();
                    let cy = (r.top + r.bottom) as f32 / 2.0;
                    let (x0, x1) = (r.left as f32 + p(8.0), r.right as f32 - p(8.0));
                    let kx = x0 + (x1 - x0) * f32::from((*value).min(100)) / 100.0;
                    gfx::fill_round_rect(px, bw, bh, RectF::new(x0, cy - p(2.0), x1 - x0, p(4.0)), p(2.0), theme::mix(t.border, t.muted, 0.5), 1.0);
                    gfx::fill_round_rect(px, bw, bh, RectF::new(x0, cy - p(2.0), kx - x0, p(4.0)), p(2.0), ACCENT, 1.0);
                    let hov = hover == Some(*hot) || pressed == Some(*hot);
                    gfx::fill_circle(px, bw, bh, kx, cy, p(if hov { 8.0 } else { 7.0 }), ACCENT, 1.0);
                    gfx::fill_circle(px, bw, bh, kx, cy, p(3.0), ON_ACCENT, 1.0);
                }
                Item::Progress { r, pct } => {
                    let px = dib.px();
                    let rad = (r.bottom - r.top) as f32 / 2.0;
                    gfx::fill_round_rect(px, bw, bh, rf(*r), rad, theme::mix(t.border, t.muted, 0.4), 1.0);
                    let wdt = (r.right - r.left) as f32 * f32::from((*pct).min(100)) / 100.0;
                    if wdt > 0.5 {
                        gfx::fill_round_rect(px, bw, bh, RectF::new(r.left as f32, r.top as f32, wdt.max(rad * 2.0), (r.bottom - r.top) as f32), rad, ACCENT, 1.0);
                    }
                }
                Item::Row { r, on, hot, .. } => {
                    let px = dib.px();
                    if *on {
                        gfx::fill_round_rect(px, bw, bh, rf(*r), p(10.0), ACCENT, 0.10);
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), p(10.0), 1.0, ACCENT, 0.9);
                    } else if hover == Some(*hot) {
                        gfx::fill_round_rect(px, bw, bh, rf(*r), p(10.0), t.raised, 1.0);
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), p(10.0), 1.0, t.border, 1.0);
                    }
                }
                Item::Badge { r, mark, color, logo } => {
                    let px = dib.px();
                    let rad = (r.bottom - r.top) as f32 * 0.28;
                    let side = r.bottom - r.top;
                    // The provider's real logo on a quiet tile; the lettered badge only when there is none.
                    let inner = (side as f32 * 0.66).round() as i32;
                    if let Some(img) = crate::assets::provider_logo(logo, t.dark, inner) {
                        gfx::fill_round_rect(px, bw, bh, rf(*r), rad, t.raised, 1.0);
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), rad, 1.0, t.border, 1.0);
                        let off = (side - inner) / 2;
                        gfx::blit(px, bw, bh, &img, r.left + off, r.top + off, 256);
                        continue;
                    }
                    let (fill, ink, ring) = badge_colors(*color, &t);
                    gfx::fill_round_rect(px, bw, bh, rf(*r), rad, fill, 1.0);
                    if ring {
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), rad, 1.0, t.border, 1.0);
                    }
                    // Semibold when it fits comfortably, else the small face ("OR", "DS").
                    let fits = {
                        let _f = crate::text::Select::font(dcm, fonts.get(F::Semi));
                        crate::text::width(dcm, mark) <= (r.right - r.left) * 9 / 16
                    };
                    let font = if fits { F::Semi } else { F::Small };
                    crate::text::draw_line(dcm, fonts.get(font), mark, *r, ink, DT_CENTER);
                }
                Item::Thumb { r } => {
                    let px = dib.px();
                    gfx::fill_round_rect(px, bw, bh, rf(*r), (r.right - r.left) as f32 / 2.0, t.muted, 0.6);
                }
                Item::Panel { r } => {
                    let px = dib.px();
                    gfx::fill_round_rect(px, bw, bh, rf(*r), p(10.0), t.raised, 1.0);
                    gfx::stroke_round_rect(px, bw, bh, rf(*r), p(10.0), 1.0, t.border, 1.0);
                }
                Item::Segment { r, s, on, hot } => {
                    if *on {
                        let px = dib.px();
                        gfx::fill_round_rect(px, bw, bh, rf(*r), p(8.0), t.surface, 1.0);
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), p(8.0), 1.0, t.border, 1.0);
                    }
                    let color = if *on || hover == Some(*hot) { t.text } else { t.secondary };
                    crate::text::draw_line(dcm, fonts.get(if *on { F::Semi } else { F::Label }), s, *r, color, DT_CENTER);
                }
                Item::Chip { r, s, on, hot } => {
                    let px = dib.px();
                    let rad = (r.bottom - r.top) as f32 / 2.0;
                    if *on {
                        gfx::fill_round_rect(px, bw, bh, rf(*r), rad, ACCENT, 0.16);
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), rad, 1.0, ACCENT, 1.0);
                    } else {
                        let hov = hover == Some(*hot);
                        gfx::fill_round_rect(px, bw, bh, rf(*r), rad, t.raised, 1.0);
                        let edge = if hov { theme::mix(t.border, t.text, 0.35) } else { t.border };
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), rad, 1.0, edge, 1.0);
                    }
                    let color = if *on { t.text } else { t.secondary };
                    crate::text::draw_line(dcm, fonts.get(F::Label), s, *r, color, DT_CENTER);
                }
                Item::Field { r, edit, button } => {
                    let px = dib.px();
                    gfx::fill_round_rect(px, bw, bh, rf(*r), p(10.0), t.raised, 1.0);
                    let (edge, width) = if focus == Some(*edit) { (ACCENT, p(1.5)) } else { (t.border, 1.0) };
                    gfx::stroke_round_rect(px, bw, bh, rf(*r), p(10.0), width, edge, 1.0);
                    if let Some((g, hot)) = button
                        && let (_, Some(b)) = self.field_parts(*r, Some(*g))
                    {
                        let hov = hover == Some(*hot);
                        self.paint_glyph(&mut dib, *g, b, if hov { t.text } else { t.secondary }, fonts);
                    }
                }
                Item::Pick { r, s, active, hot } => {
                    let px = dib.px();
                    gfx::fill_round_rect(px, bw, bh, rf(*r), p(10.0), t.raised, 1.0);
                    let edge = if *active {
                        ACCENT
                    } else if hover == Some(*hot) {
                        theme::mix(t.border, t.text, 0.35)
                    } else {
                        t.border
                    };
                    gfx::stroke_round_rect(px, bw, bh, rf(*r), p(10.0), if *active { p(1.5) } else { 1.0 }, edge, 1.0);
                    let tr = rect(r.left + self.px(12.0), r.top, r.right - self.px(12.0), r.bottom);
                    crate::text::draw_line(dcm, fonts.get(F::Ui), s, tr, if *active { t.secondary } else { t.text }, DT_LEFT);
                }
                Item::Toggle { r, on, .. } => {
                    let (tw, th) = (p(36.0), p(20.0));
                    let (x, y) = (r.right as f32 - tw, (r.top + r.bottom) as f32 / 2.0 - th / 2.0);
                    let px = dib.px();
                    let track = if *on { ACCENT } else { theme::mix(t.border, t.muted, 0.5) };
                    gfx::fill_round_rect(px, bw, bh, RectF::new(x, y, tw, th), th / 2.0, track, 1.0);
                    let kr = th / 2.0 - p(3.0);
                    let kx = if *on { x + tw - th / 2.0 } else { x + th / 2.0 };
                    gfx::fill_circle(px, bw, bh, kx, y + th / 2.0, kr, 0xFFFFFF, 1.0);
                }
                Item::Button { r, s, style, enabled, hot } => {
                    let hov = *enabled && hover == Some(*hot);
                    let down = *enabled && pressed == Some(*hot);
                    let px = dib.px();
                    let rad = p(9.0);
                    let color = match style {
                        Btn::Primary => {
                            let fill = if down { ACCENT_PRESSED } else if hov { ACCENT_HOVER } else { ACCENT };
                            gfx::fill_round_rect(px, bw, bh, rf(*r), rad, fill, if *enabled { 1.0 } else { 0.4 });
                            ON_ACCENT
                        }
                        Btn::Secondary => {
                            let fill = if down { t.border } else if hov { theme::mix(t.raised, t.border, 0.5) } else { t.raised };
                            gfx::fill_round_rect(px, bw, bh, rf(*r), rad, fill, 1.0);
                            gfx::stroke_round_rect(px, bw, bh, rf(*r), rad, 1.0, t.border, 1.0);
                            if *enabled { t.text } else { t.muted }
                        }
                        Btn::Link => {
                            if hov {
                                t.text
                            } else {
                                t.secondary
                            }
                        }
                    };
                    let font = if *style == Btn::Link { F::Label } else { F::Semi };
                    crate::text::draw_line(dcm, fonts.get(font), s, *r, color, DT_CENTER);
                }
                Item::Icon { r, glyph, hot } => {
                    if hover == Some(*hot) {
                        let px = dib.px();
                        gfx::fill_round_rect(px, bw, bh, rf(*r), p(8.0), t.raised, 1.0);
                    }
                    let color = if hover == Some(*hot) { t.text } else { t.secondary };
                    self.paint_glyph(&mut dib, *glyph, *r, color, fonts);
                }
                Item::Image { x, y, slot } => {
                    if let Some(img) = images.get(*slot) {
                        gfx::blit(dib.px(), bw, bh, img, *x, *y, 256);
                    }
                }
                Item::Dots { r, n, on } => {
                    let (d, gap) = (p(6.0), p(8.0));
                    let total = *n as f32 * d + (*n as f32 - 1.0).max(0.0) * gap + p(10.0);
                    let mut x = (r.left + r.right) as f32 / 2.0 - total / 2.0;
                    let cy = (r.top + r.bottom) as f32 / 2.0;
                    let px = dib.px();
                    for i in 0..*n {
                        let wdt = if i == *on { d + p(10.0) } else { d };
                        let color = if i == *on { ACCENT } else { t.border };
                        gfx::fill_round_rect(px, bw, bh, RectF::new(x, cy - d / 2.0, wdt, d), d / 2.0, color, 1.0);
                        x += wdt + gap;
                    }
                }
                Item::List { r, rows, sel, first, row_h, empty, hot } => {
                    {
                        let px = dib.px();
                        gfx::shadow(px, bw, bh, rf(*r), p(10.0), p(4.0), p(14.0), 0x000000, if t.dark { 0.45 } else { 0.18 });
                        gfx::fill_round_rect(px, bw, bh, rf(*r), p(10.0), t.raised, 1.0);
                        gfx::stroke_round_rect(px, bw, bh, rf(*r), p(10.0), 1.0, t.border, 1.0);
                    }
                    let inner = rect(r.left + self.px(4.0), r.top + self.px(4.0), r.right - self.px(4.0), r.bottom - self.px(4.0));
                    if rows.is_empty() {
                        let er = rect(inner.left + self.px(10.0), inner.top, inner.right - self.px(10.0), inner.bottom);
                        let wr = crate::text::wrap(dcm, fonts.get(F::Label), empty, (er.right - er.left).max(1));
                        let y = (inner.top + inner.bottom) / 2 - wr.h() / 2;
                        crate::text::draw_wrapped(dcm, fonts.get(F::Label), &wr, er.left, y, t.muted, usize::MAX);
                        continue;
                    }
                    let visible = ((inner.bottom - inner.top) / (*row_h).max(1)) as usize;
                    for (k, row) in rows.iter().enumerate().skip(*first).take(visible) {
                        let y = inner.top + (k - first) as i32 * row_h;
                        let rr = rect(inner.left, y, inner.right, y + row_h);
                        let px = dib.px();
                        if *sel == Some(k) {
                            gfx::fill_round_rect(px, bw, bh, rf(rr), p(7.0), ACCENT, 0.16);
                        } else if hover == Some(hot(k)) {
                            gfx::fill_round_rect(px, bw, bh, rf(rr), p(7.0), theme::mix(t.raised, t.border, 0.7), 1.0);
                        }
                        let tr = rect(rr.left + self.px(10.0), rr.top, rr.right - self.px(10.0), rr.bottom);
                        crate::text::draw_line(dcm, fonts.get(F::Ui), row, tr, t.text, DT_LEFT);
                    }
                    if rows.len() > visible && visible > 0 {
                        let track = (inner.bottom - inner.top) as f32;
                        let th = (track * visible as f32 / rows.len() as f32).max(p(18.0));
                        let ty = inner.top as f32 + (track - th) * (*first as f32 / (rows.len() - visible) as f32);
                        let px = dib.px();
                        gfx::fill_round_rect(px, bw, bh, RectF::new(r.right as f32 - p(6.0), ty, p(3.0), th), p(1.5), t.muted, 0.6);
                    }
                }
            }
        }
        // SAFETY: copy the finished frame to the window.
        unsafe { BitBlt(dc, 0, 0, w, h, Some(dib.dc), 0, 0, SRCCOPY) }.is_ok()
    }

    fn paint_glyph(&self, dib: &mut Dib, g: Glyph, r: RECT, color: u32, fonts: &Fonts) {
        let (bw, bh) = (dib.w, dib.h);
        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let p = |d: f64| self.px(d) as f32;
        match g {
            Glyph::Close => {
                let a = p(5.0);
                let px = dib.px();
                gfx::stroke_line(px, bw, bh, (cx - a, cy - a), (cx + a, cy + a), p(1.5), color, 1.0);
                gfx::stroke_line(px, bw, bh, (cx - a, cy + a), (cx + a, cy - a), p(1.5), color, 1.0);
            }
            Glyph::Chevron => {
                let a = p(4.5);
                let px = dib.px();
                gfx::stroke_line(px, bw, bh, (cx - a, cy - a / 2.0), (cx, cy + a / 2.0), p(1.6), color, 1.0);
                gfx::stroke_line(px, bw, bh, (cx + a, cy - a / 2.0), (cx, cy + a / 2.0), p(1.6), color, 1.0);
            }
            Glyph::Word(s) => crate::text::draw_line(dib.dc, fonts.get(F::Label), s, r, color, DT_CENTER),
            Glyph::Icon(s) => crate::text::draw_line(dib.dc, fonts.icons.0, s, r, color, DT_CENTER),
        }
    }

    /// Hover tracking: start WM_MOUSELEAVE notifications once per entry.
    pub fn track_leave(&mut self) {
        if self.tracking {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: tme is fully initialised for our own window.
        self.tracking = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
    }

    pub fn left(&mut self) {
        self.tracking = false;
    }

    /// The edit after (or before) `from` among the visible ones, wrapping around.
    pub fn next_edit(&self, from: Option<usize>, back: bool) -> Option<usize> {
        // SAFETY: plain queries on our own children.
        let shown: Vec<usize> = (0..self.edits.len()).filter(|&i| unsafe { IsWindowVisible(self.edits[i]) }.as_bool()).collect();
        if shown.is_empty() {
            return None;
        }
        let pos = from.and_then(|f| shown.iter().position(|&i| i == f));
        let n = shown.len();
        Some(match (pos, back) {
            (None, false) => shown[0],
            (None, true) => shown[n - 1],
            (Some(k), false) => shown[(k + 1) % n],
            (Some(k), true) => shown[(k + n - 1) % n],
        })
    }

    /// Focus EDIT `i` and select its text. Its EN_SETFOCUS/EN_KILLFOCUS are missed while the caller holds the
    /// window state, so the focus ring is read from `GetFocus` at paint time.
    pub fn focus(&self, i: usize) {
        if let Some(&e) = self.edits.get(i) {
            focus_edit(e);
        }
        self.invalidate();
    }

    /// The EDIT that has the keyboard focus.
    pub fn focused(&self) -> Option<usize> {
        // SAFETY: plain query.
        let f = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        self.edit_index(f)
    }

    /// Which EDIT index `hwnd` is.
    pub fn edit_index(&self, hwnd: HWND) -> Option<usize> {
        self.edits.iter().position(|&e| e == hwnd)
    }
}

/// Focus an EDIT and select its text.
pub(crate) fn focus_edit(e: HWND) {
    // SAFETY: our own child.
    unsafe {
        let _ = SetFocus(Some(e));
        SendMessageW(e, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

pub(crate) fn edit_text(edit: HWND) -> String {
    // SAFETY: buffer sized from the current length.
    unsafe {
        let n = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(edit, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got.min(n)])
    }
}

/// Set an EDIT's text without it counting as the user typing.
pub(crate) fn set_text(edit: HWND, s: &str) {
    let w = win::wide(s);
    PROGRAMMATIC.with(|p| p.set(true));
    // SAFETY: our own EDIT; w is null-terminated.
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
    }
    PROGRAMMATIC.with(|p| p.set(false));
}

/// True while [`set_text`] runs (its EN_CHANGE is not the user typing).
pub(crate) fn programmatic() -> bool {
    PROGRAMMATIC.with(Cell::get)
}

pub(crate) fn set_cue(edit: HWND, s: &str) {
    let w = win::wide(s);
    // SAFETY: EM_SETCUEBANNER copies the string (common controls v6; ignored otherwise).
    unsafe { SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w.as_ptr() as isize))) };
}

/// Show (or mask with •) a password EDIT's text.
pub(crate) fn reveal(edit: HWND, show: bool) {
    // U+25CF is the bullet common controls v6 masks with by default.
    let ch = if show { 0 } else { 0x25CF };
    // SAFETY: our own EDIT; repaint after changing the mask.
    unsafe {
        SendMessageW(edit, EM_SETPASSWORDCHAR, Some(WPARAM(ch)), Some(LPARAM(0)));
        let _ = InvalidateRect(Some(edit), None, true);
    }
}

pub(crate) fn client_cursor(hwnd: HWND) -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid out-pointer, our own window.
    unsafe {
        let _ = GetCursorPos(&mut p);
        let _ = ScreenToClient(hwnd, &mut p);
    }
    (p.x, p.y)
}

/// WM_CTLCOLOREDIT / WM_CTLCOLORSTATIC: paint EDITs in the theme's colours.
pub(crate) fn ctl_color(wp: WPARAM, colors: Colors) -> LRESULT {
    let dc = HDC(wp.0 as *mut _);
    // SAFETY: the DC passed by the EDIT for this paint.
    unsafe {
        SetTextColor(dc, win::rgb(colors.0));
        SetBkColor(dc, win::rgb(colors.1));
    }
    LRESULT(colors.2)
}

/// WM_SETCURSOR: a hand over clickable things, the arrow elsewhere in the client area.
pub(crate) fn set_cursor(hand: bool, lp: LPARAM) -> bool {
    if !hand && (lp.0 & 0xFFFF) as u32 != 1 {
        return false;
    }
    // SAFETY: stock cursors.
    unsafe {
        if let Ok(c) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
            SetCursor(Some(c));
        }
    }
    true
}

/// WM_NCHITTEST in the title area (and nothing clickable there): drag the window.
pub(crate) fn caption_hit(hwnd: HWND, lp: LPARAM, title_h: i32, clickable: impl Fn(i32, i32) -> bool) -> Option<LRESULT> {
    let mut p = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
    // SAFETY: valid in/out pointer, our own window.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    (p.y >= 0 && p.y < title_h && !clickable(p.x, p.y)).then_some(LRESULT(HTCAPTION as isize))
}

fn ctrl_down() -> bool {
    // SAFETY: plain key-state query.
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

pub(crate) fn key_down(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    // SAFETY: plain key-state query.
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

/// Delete the word before the caret (Ctrl+Backspace), which a plain EDIT does not do.
fn delete_word(edit: HWND) {
    let text: Vec<u16> = win::utf16(&edit_text(edit));
    let (mut start, mut end) = (0u32, 0u32);
    // SAFETY: out-pointers to locals.
    unsafe {
        SendMessageW(edit, EM_GETSEL, Some(WPARAM(&mut start as *mut u32 as usize)), Some(LPARAM(&mut end as *mut u32 as isize)))
    };
    let mut i = (start as usize).min(text.len());
    if start == end {
        while i > 0 && text[i - 1] == b' ' as u16 {
            i -= 1;
        }
        while i > 0 && text[i - 1] != b' ' as u16 {
            i -= 1;
        }
    }
    let empty = [0u16];
    // SAFETY: select, then replace with an empty string.
    unsafe {
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(i)), Some(LPARAM(end as isize)));
        SendMessageW(edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(empty.as_ptr() as isize)));
    }
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN};
    let orig: WNDPROC = {
        let raw = EDIT_PROC.with(Cell::get);
        // SAFETY: raw is the EDIT class proc returned by SetWindowLongPtrW (a valid WNDPROC) or 0 (None).
        unsafe { std::mem::transmute::<isize, WNDPROC>(raw) }
    };
    match msg {
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            if [VK_RETURN.0, VK_ESCAPE.0, VK_TAB.0, VK_UP.0, VK_DOWN.0].contains(&vk) {
                // SAFETY: asking our own parent window; it answers synchronously on this thread.
                let handled = unsafe {
                    let parent = GetParent(hwnd).unwrap_or_default();
                    SendMessageW(parent, WM_FORM_KEY, Some(wp), Some(LPARAM(hwnd.0 as isize)))
                };
                if handled.0 != 0 {
                    return LRESULT(0);
                }
            }
            if vk == b'A' as u16 && ctrl_down() {
                // SAFETY: select all in our own EDIT.
                unsafe { SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))) };
                return LRESULT(0);
            }
            if vk == VK_BACK.0 && ctrl_down() {
                delete_word(hwnd);
                return LRESULT(0);
            }
        }
        // Enter, Esc, Tab, Ctrl+A and Ctrl+Backspace would beep or insert junk in a plain EDIT.
        WM_CHAR if matches!(wp.0, 0x0D | 0x1B | 0x09 | 0x01 | 0x7F) => return LRESULT(0),
        _ => {}
    }
    // SAFETY: everything else goes to the EDIT itself.
    unsafe { CallWindowProcW(orig, hwnd, msg, wp, lp) }
}

// ---------------------------------------------------------------------------------------------------------------
// The Settings window
// ---------------------------------------------------------------------------------------------------------------

const TITLE_H: f64 = 52.0;
/// Where the tab's content starts (under the title and the tabs).
const BODY_TOP: f64 = 104.0;
/// The footer's height (Cancel, Save).
const FOOTER_H: f64 = 64.0;

/// EDIT children, in tab order.
const E_BASE: usize = 0;
const E_KEY: usize = 1;
const E_MODEL: usize = 2;
/// Your own wake phrase.
const E_WAKE: usize = 3;
const PASSWORDS: [bool; 4] = [false, true, false, false];
/// Ready-made wake phrases (the last chip is "Custom").
const WAKE_PRESETS: [&str; 3] = ["Foxy", "Hey Foxy", "OK Foxy"];
/// The Ollama model Settings offers to pull: good at tool calls, fits in 8 GB of memory.
pub(crate) const OLLAMA_RECOMMENDED: &str = "qwen3:8b";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Model,
    Voice,
    General,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hot {
    Close,
    Back,
    Tab(Tab),
    /// Something in the provider / model area.
    C(CHot),
    Effort(usize),
    Size(usize),
    Theme(usize),
    FullAccess,
    SharedCursor,
    WakeWord,
    Hotkey,
    VoiceHotkey,
    /// The language box (opens or closes its list).
    Language,
    /// A row of the language list: 0 is Automatic, then [`Lang::ALL`].
    LangRow(usize),
    Test,
    Cancel,
    Save,
    Sounds,
    Volume,
    SpeakReplies,
    /// A wake phrase chip: a preset, or [`WAKE_PRESETS`]`.len()` for "Custom".
    WakePhrase(usize),
    Sensitivity,
    /// Offline speech model `i` of the list: use it, download it, delete it.
    ModelUse(usize),
    ModelGet(usize),
    ModelDelete(usize),
    ModelCancel,
    OllamaPull,
}

struct Window {
    c: Chrome,
    visible: bool,
    tab: Tab,
    s: Settings,
    connect: Connect,
    recording: Option<String>,
    /// The recorder is for the voice shortcut (Voice tab), not Foxy's hotkey.
    recording_voice: bool,
    hotkey_note: Option<(String, Tone)>,
    voice_note: Option<(String, Tone)>,
    /// The language list is open, scrolled to this row.
    lang_list: Option<usize>,
    /// The language saved when the window opened (Cancel goes back to it).
    lang_saved: Lang,
    hover: Option<Hot>,
    pressed: Option<Hot>,
    items: Vec<Item<Hot>>,
    /// The tab's content is scrolled up this far, and how tall it was at the last layout.
    scroll: i32,
    content_h: i32,
    /// A slider being dragged.
    sliding: Option<Hot>,
    /// The wake phrase is the user's own (the text box shows).
    wake_custom: bool,
    /// The data notice for the chosen provider must be agreed to before saving.
    disclose_pending: bool,
    /// The offline speech models, as the app last reported them.
    models: Vec<crate::VoiceModelInfo>,
    /// Ollama's models (None: not running or not asked).
    ollama: Option<crate::OllamaInfo>,
}

thread_local! {
    static STATE: RefCell<Option<Window>> = const { RefCell::new(None) };
    static COLORS: Cell<Colors> = const { Cell::new((0xFAF9F5, 0x30302E, 0)) };
    /// The offline speech engine, as the app last reported it.
    static ENGINE: Cell<VoiceEngine> = const { Cell::new(VoiceEngine::Unknown) };
}

fn with<R>(f: impl FnOnce(&mut Window) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// Create the Settings page inside the chat window `parent` (hidden until [`show`]).
pub fn init(parent: HWND) -> anyhow::Result<()> {
    let c = Chrome::new_child("FoxyFaceSettings", t(Msg::SettingsTitle), Some(settings_proc), &PASSWORDS, &COLORS, parent)?;
    crate::guard::register(c.hwnd, "Settings page", crate::guard::Kind::Painted, || {
        // (None: one of the two is busy; the guard asks again.)
        let page = with(|w| w.visible)?;
        Some(page && crate::popup::page_on_screen()?)
    }, close);
    STATE.with(|s| {
        *s.borrow_mut() = Some(Window {
            c,
            visible: false,
            tab: Tab::Model,
            s: Settings::default(),
            connect: Connect::new(E_BASE, E_KEY, E_MODEL),
            recording: None,
            recording_voice: false,
            hotkey_note: None,
            voice_note: None,
            lang_list: None,
            lang_saved: Lang::Auto,
            hover: None,
            pressed: None,
            items: Vec::new(),
            scroll: 0,
            content_h: 0,
            sliding: None,
            wake_custom: false,
            disclose_pending: false,
            models: Vec::new(),
            ollama: None,
        })
    });
    Ok(())
}

pub fn destroy() {
    with(|w| {
        w.connect.stop_wait(&w.c);
        w.c.destroy();
    });
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Open the window with `s` (or just bring it forward if it is already open).
pub fn show(s: Settings) {
    let fresh = with(|w| {
        if w.visible {
            return false;
        }
        w.load(s);
        w.c.apply_theme(theme_for(&w.s.theme));
        w.visible = true;
        if w.s.has_key {
            w.connect.start_probe(&w.c);
        }
        true
    });
    if fresh.is_some() {
        open_page();
    }
    if fresh == Some(true) {
        ui::emit(FaceEvent::OllamaList);
    }
}

/// Put the page on screen: the chat opens (as the full chat) with Settings over it, and the page takes the keys.
fn open_page() {
    crate::popup::show_page(true);
    let (w, h) = crate::popup::client_size();
    fit_page(w, h);
    let hwnd = with(|w| {
        crate::guard::showing(w.c.hwnd);
        // SAFETY: our own child window.
        unsafe {
            let _ = ShowWindow(w.c.hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOW);
        }
        w.relayout();
        w.c.hwnd
    });
    if let Some(hwnd) = hwnd {
        // SAFETY: focus our own child (the chat already has the foreground).
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// The chat window was resized (or opened): the page fills it.
pub fn fit_page(w: i32, h: i32) {
    with(|win_| {
        let dpi = crate::popup::dpi();
        if dpi != 0 {
            win_.c.apply_dpi(dpi);
        }
        // SAFETY: our own child.
        unsafe {
            let _ = SetWindowPos(win_.c.hwnd, None, 0, 0, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
        }
        win_.relayout();
    });
}

/// The keyboard goes to the page (the chat was activated while it shows).
pub fn focus_page() {
    let hwnd = with(|w| w.visible.then_some(w.c.hwnd)).flatten();
    if let Some(hwnd) = hwnd {
        // SAFETY: our own child.
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// The chat closed while the page showed: drop the changes (as Cancel does).
pub fn cancel_page() {
    if with(|w| w.visible).unwrap_or(false) {
        hide();
    }
}

/// The offline speech models changed (catalog, download progress).
pub fn voice_models(mut list: Vec<crate::VoiceModelInfo>) {
    with(|w| {
        // While the page is open, the model picked there (not saved yet) stays the one marked.
        if w.visible && !w.s.voice_model.is_empty() {
            for m in &mut list {
                m.chosen = m.id == w.s.voice_model;
            }
        }
        w.models = list;
        if w.visible && w.tab == Tab::Voice {
            w.relayout();
        }
    });
}

/// Ollama's models (or that it isn't running), and a pull's progress.
pub fn ollama(info: Option<crate::OllamaInfo>) {
    with(|w| {
        w.ollama = info;
        if w.visible && w.tab == Tab::Model {
            w.relayout();
        }
    });
}

/// A shortcut couldn't be registered: show Settings again on its tab (General, or Voice for the voice shortcut)
/// with the reason.
pub fn hotkey_failed(which: Which, e: &str) {
    let open = with(|w| {
        let note = Some((e.to_string(), Tone::Bad));
        match which {
            Which::Main => {
                w.tab = Tab::General;
                w.s.hotkey = hotkey::current_label(which);
                w.hotkey_note = note;
            }
            Which::Voice => {
                w.tab = Tab::Voice;
                w.s.voice_hotkey = hotkey::current_label(which);
                w.voice_note = note;
            }
        }
        let fresh = !w.visible;
        if fresh {
            w.c.apply_theme(theme_for(&w.s.theme));
            w.visible = true;
        }
        w.relayout();
        fresh
    });
    if open.is_some() {
        open_page();
    }
}

/// One of Foxy's registered shortcuts was pressed. Windows hands those to the hotkey, not to this window, so
/// while the recorder waits for a key the press is recorded here instead. Returns true when it was used.
pub fn hotkey_pressed(which: Which) -> bool {
    with(|w| {
        if w.recording.is_none() {
            return false;
        }
        w.accept(Ok(hotkey::current_label(which)));
        w.relayout();
        true
    })
    .unwrap_or(false)
}

/// Models found at an endpoint (answer to a probe).
pub fn models(list: &ModelList) {
    with(|w| {
        if w.visible && w.connect.models(&w.c, list) {
            w.relayout();
        }
    });
}

/// A browser sign-in finished: on success the key is in the field and the window comes back to the front.
pub fn signed_in(id: u32, result: &Result<Secret, String>) {
    let front = with(|w| {
        if !w.visible {
            return None;
        }
        let got = w.connect.signed_in(&w.c, id, result);
        w.relayout();
        got.then_some(())
    })
    .flatten();
    if front.is_some() {
        crate::popup::show_card();
        focus_page();
    }
}

/// Local model servers that answered.
pub fn local(found: &[String]) {
    with(|w| {
        w.connect.local(found);
        if w.visible {
            w.relayout();
        }
    });
}

/// The offline speech engine's state changed (installed, downloading…): Settings › Voice shows it.
pub fn voice_engine(e: VoiceEngine) {
    if ENGINE.with(|g| g.replace(e)) == e {
        return;
    }
    with(|w| {
        if w.visible && w.tab == Tab::Voice {
            w.relayout();
        }
    });
}

/// Close without saving: everything goes back to the saved theme and language if the user was previewing others.
fn hide() {
    let saved = with(|w| w.lang_saved);
    close();
    crate::popup::restyle();
    if let Some(lang) = saved
        && lang.resolve() != i18n::current()
    {
        i18n::set(lang);
        ui::relanguage();
    }
}

/// The interface language changed: new title, fonts and words.
pub fn relanguage() {
    with(|w| {
        w.c.relanguage(t(Msg::SettingsTitle));
        w.connect.relanguage(&w.c);
        if w.visible {
            w.relayout();
        }
    });
}

/// The choices of the language list: Automatic, then every language.
fn lang_choices() -> Vec<Lang> {
    std::iter::once(Lang::Auto).chain(Lang::ALL).collect()
}

/// How a language choice reads: its own name, or "Automatic (Windows language)".
fn lang_label(l: Lang) -> String {
    if l == Lang::Auto { t(Msg::LanguageAuto).to_string() } else { l.native_name().to_string() }
}

fn close() {
    let closed = with(|w| {
        if !w.visible {
            return false;
        }
        w.visible = false;
        w.sliding = None;
        w.disclose_pending = false;
        w.connect.stop_wait(&w.c);
        w.connect.close_drop();
        w.recording = None;
        w.lang_list = None;
        w.hover = None;
        w.pressed = None;
        // Typed keys are not kept around once the window closes.
        set_text(w.c.edits[E_KEY], "");
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(w.c.hwnd, SW_HIDE);
        }
        true
    })
    .unwrap_or(false);
    if closed {
        // Back to the conversation.
        crate::popup::show_page(false);
    }
}

fn save() {
    let s = with(|w| w.validated()).flatten();
    // A new provider sees what is on screen: the user agrees to that before it is saved.
    let s = s.and_then(|s| {
        with(|w| {
            let host = data_host(&s.base_url);
            if host.as_deref().is_some_and(|h| h != w.s.disclosed) && !w.disclose_pending {
                w.disclose_pending = true;
                w.tab = Tab::Model;
                w.scroll = i32::MAX;
                w.relayout();
                return None;
            }
            Some(Settings { disclosed: host.unwrap_or_else(|| w.s.disclosed.clone()), ..s })
        })
        .flatten()
    });
    if let Some(s) = s {
        ui::emit(FaceEvent::SaveSettings(s));
        // The chat already shows the chosen theme (live preview), and the app re-applies it once saved.
        close();
    }
}

/// The host that sees the user's screen text and screenshots for this endpoint, or None when the model runs on
/// this PC (nothing leaves it).
pub(crate) fn data_host(base: &str) -> Option<String> {
    let rest = base.trim().split("://").nth(1).unwrap_or(base.trim());
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let name = if host.starts_with('[') { host.split(']').next().unwrap_or(host).trim_start_matches('[') } else { host.split(':').next().unwrap_or(host) };
    let local = name.is_empty() || name.eq_ignore_ascii_case("localhost") || name == "::1" || name.starts_with("127.") || name.ends_with(".localhost");
    (!local).then(|| name.to_ascii_lowercase())
}

/// What to say about a custom wake phrase (None: nothing to warn about).
fn wake_note(phrase: &str) -> Option<(String, Tone)> {
    use foxy_voice::keyword::Check;
    match foxy_voice::keyword::check(phrase) {
        Check::Good => None,
        Check::Empty => Some((t(Msg::WakeEmpty).into(), Tone::Bad)),
        Check::NotLetters => Some((t(Msg::WakeLetters).into(), Tone::Bad)),
        Check::TooLong => Some((t(Msg::WakeTooLong).into(), Tone::Bad)),
        Check::TooShort => Some((t(Msg::WakeTooShort).into(), Tone::Muted)),
        Check::Common(word) => Some((tf(Msg::WakeCommon, &[("word", &word)]), Tone::Muted)),
    }
}

impl Window {
    fn load(&mut self, s: Settings) {
        self.connect.load(&self.c, &s);
        self.tab = Tab::Model;
        self.recording = None;
        self.hotkey_note = None;
        self.voice_note = None;
        self.lang_list = None;
        // Without a saved choice (Settings built elsewhere), Cancel keeps the language in use now.
        let empty = s.language.trim().is_empty();
        self.lang_saved = if empty { i18n::current() } else { i18n::from_setting(Some(&s.language)) };
        self.scroll = 0;
        self.sliding = None;
        self.disclose_pending = false;
        self.wake_custom = !s.wake_phrase.is_empty() && !WAKE_PRESETS.iter().any(|p| p.eq_ignore_ascii_case(&s.wake_phrase));
        set_text(self.c.edits[E_WAKE], if self.wake_custom { &s.wake_phrase } else { "" });
        self.s = s;
        if !empty {
            self.s.language = self.lang_saved.code().to_string();
        }
        // Opened on another tab for a demo or a screenshot (FOXY_SETTINGS_TAB=voice|general|language, the last
        // with the language list open).
        self.tab = match std::env::var("FOXY_SETTINGS_TAB").unwrap_or_default().to_ascii_lowercase().as_str() {
            "voice" => Tab::Voice,
            "general" => Tab::General,
            "language" => {
                self.lang_list = Some(0);
                Tab::General
            }
            _ => Tab::Model,
        };
    }

    /// The window's values as Settings (typed keys included, once).
    fn collect(&self) -> Settings {
        self.connect.fill(&self.c, self.s.clone())
    }

    /// [`Window::collect`], or None after pointing at what is wrong.
    fn validated(&mut self) -> Option<Settings> {
        if let Some(why) = self.connect.problem(&self.c) {
            self.tab = Tab::Model;
            self.connect.picking = false;
            self.connect.note = Some((why, Tone::Bad));
            self.relayout();
            self.c.focus(self.connect.problem_edit());
            return None;
        }
        let mut s = self.collect();
        if self.wake_custom {
            let phrase = edit_text(self.c.edits[E_WAKE]).split_whitespace().collect::<Vec<_>>().join(" ");
            if !foxy_voice::keyword::check(&phrase).usable() {
                self.tab = Tab::Voice;
                self.relayout();
                self.c.focus(E_WAKE);
                return None;
            }
            s.wake_phrase = phrase;
        }
        if let Some(why) = voice_hotkey_problem(&s.hotkey, &s.voice_hotkey) {
            self.tab = Tab::Voice;
            self.voice_note = Some((why.into(), Tone::Bad));
            self.relayout();
            return None;
        }
        Some(s)
    }

    fn relayout(&mut self) {
        self.items = self.layout();
        let dropping = self.connect.dropping();
        let tab = self.tab;
        // Text boxes show on their tab, and only while wholly inside the scrolled area (never over the title).
        let (_, h) = self.c.client();
        let (top, bottom) = (self.c.px(BODY_TOP), h - self.c.px(FOOTER_H));
        let field = |i: usize| {
            self.items.iter().find_map(|it| match it {
                Item::Field { r, edit, .. } if *edit == i => Some(*r),
                _ => None,
            })
        };
        let hidden = |i: usize| {
            let on_tab = if i == E_WAKE { tab == Tab::Voice && self.wake_custom && self.s.wake_word } else { tab == Tab::Model };
            !on_tab || (dropping && i != E_MODEL) || field(i).is_none_or(|r| r.top < top || r.bottom > bottom)
        };
        self.c.sync_edits(&self.items, hidden);
        self.c.invalidate();
    }

    fn label_row(&self, items: &mut Vec<Item<Hot>>, y: i32, label: &str, right: Option<(String, u32)>) {
        let t = &self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        let lw = self.c.text_w(F::Semi, label) + p(4.0);
        items.push(Item::Text { r: rect(x0, y, x0 + lw, y + p(20.0)), s: label.into(), font: F::Semi, color: t.secondary, align: DT_LEFT });
        if let Some((s, color)) = right {
            items.push(Item::Text { r: rect(x0 + lw + p(12.0), y, x1, y + p(20.0)), s, font: F::Small, color, align: DT_RIGHT });
        }
    }

    /// The page: a title with a back arrow, the tabs, the tab's content (it scrolls when taller than the window),
    /// and Cancel / Save.
    fn layout(&mut self) -> Vec<Item<Hot>> {
        let t_ = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, h) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        let (top, fy) = (p(BODY_TOP), h - p(FOOTER_H));
        // The content first, at its scroll position; what runs past the top or the bottom is covered below.
        let mut items = Vec::new();
        if self.tab == Tab::Model && (self.connect.picking || self.connect.dropping()) {
            // The provider list and the model list scroll by themselves.
            self.scroll = 0;
        }
        let y0 = top + p(8.0) - self.scroll;
        let end = match self.tab {
            Tab::Model => self.layout_model(&mut items, y0, fy - p(8.0)),
            Tab::Voice => self.layout_voice(&mut items, y0),
            Tab::General => self.layout_general(&mut items, y0),
        };
        let content = end - y0 + p(16.0);
        let view = fy - top;
        let max = (content - view).max(0);
        if self.scroll > max || self.content_h != content {
            self.content_h = content;
            if self.scroll > max {
                self.scroll = max;
                return self.layout();
            }
        }
        if max > 0 {
            // A thin thumb shows where you are.
            let th = (view * view / content).max(p(24.0));
            let ty = top + (view - th) * self.scroll / max;
            items.push(Item::Thumb { r: rect(w - p(7.0), ty, w - p(4.0), ty + th) });
        }
        items.push(Item::Fill { r: rect(0, 0, w, top) });
        items.push(Item::Fill { r: rect(0, fy, w, h) });
        // Title: back to the conversation.
        items.push(Item::Icon { r: rect(p(12.0), p(10.0), p(44.0), p(42.0)), glyph: Glyph::Icon("\u{E72B}"), hot: Hot::Back });
        items.push(Item::Text { r: rect(p(50.0), 0, x1 - p(40.0), p(TITLE_H)), s: t(Msg::Settings).into(), font: F::Title, color: t_.text, align: DT_LEFT });
        items.push(Item::Icon { r: rect(w - p(46.0), p(10.0), w - p(14.0), p(42.0)), glyph: Glyph::Close, hot: Hot::Close });
        // Tabs.
        let tabs = rect(x0, p(TITLE_H), x1, p(TITLE_H + 36.0));
        items.push(Item::Panel { r: tabs });
        let seg_w = (tabs.right - tabs.left - p(6.0)) / 3;
        for (i, (tab, name)) in [(Tab::Model, Msg::Model), (Tab::Voice, Msg::TabVoice), (Tab::General, Msg::TabGeneral)].into_iter().enumerate() {
            let l = tabs.left + p(3.0) + i as i32 * seg_w;
            items.push(Item::Segment { r: rect(l, tabs.top + p(3.0), l + seg_w, tabs.bottom - p(3.0)), s: t(name).into(), on: self.tab == tab, hot: Hot::Tab(tab) });
        }
        // Footer: buttons as wide as their words (88 DIP at least).
        items.push(Item::Rule { r: rect(0, fy, w, fy + 1) });
        let (by, bh) = (h - p(50.0), p(36.0));
        let bw = |s: &str| p(88.0).max(self.c.text_w(F::Semi, s) + p(28.0));
        let save_label = if self.disclose_pending { t(Msg::AgreeSave) } else { t(Msg::Save) };
        let save = rect(x1 - bw(save_label), by, x1, by + bh);
        let cancel = rect(save.left - p(8.0) - bw(t(Msg::Cancel)), by, save.left - p(8.0), by + bh);
        items.push(Item::Button { r: cancel, s: t(Msg::Cancel).into(), style: Btn::Secondary, enabled: true, hot: Hot::Cancel });
        items.push(Item::Button { r: save, s: save_label.into(), style: Btn::Primary, enabled: true, hot: Hot::Save });
        if self.tab == Tab::Model && !self.connect.picking {
            let test = t(Msg::TestConnection);
            let tw = (self.c.text_w(F::Semi, test) + p(28.0)).min(cancel.left - p(8.0) - x0);
            if tw > p(60.0) {
                items.push(Item::Button { r: rect(x0, by, x0 + tw, by + bh), s: test.into(), style: Btn::Secondary, enabled: true, hot: Hot::Test });
            }
        }
        if self.tab == Tab::Model
            && let Some(list) = self.connect.list_item(&self.c, &items, p(104.0), fy - p(8.0), |i| Hot::C(CHot::Row(i)))
        {
            items.push(list);
        }
        if self.tab == Tab::General
            && let Some(list) = self.lang_list_item(&items, fy - p(8.0))
        {
            items.push(list);
        }
        items
    }

    fn layout_model(&self, items: &mut Vec<Item<Hot>>, y: i32, bottom: i32) -> i32 {
        let t_ = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        if self.connect.picking {
            self.label_row(items, y, t(Msg::ChooseBrain), None);
            return self.connect.layout(&self.c, items, (x0, x1, y + p(24.0), bottom), Hot::C);
        }
        let mut y = self.connect.layout(&self.c, items, (x0, x1, y, bottom), Hot::C);
        let base = self.connect.p().base;
        self.label_row(items, y, t(Msg::ThinkingEffort), None);
        let names = [t(Msg::EffortLow), t(Msg::EffortMedium), t(Msg::EffortHigh)];
        items.extend(self.c.chips(x0, y + p(22.0), &names, effort_index(&self.s.effort, base), Hot::Effort));
        y += p(66.0);
        // Ollama on this PC: its models, and one click to get a good one.
        if self.connect.p().id == "ollama"
            && let Some(o) = &self.ollama
        {
            let have = if o.models.is_empty() { t(Msg::OllamaNone).to_string() } else { o.models.join(", ") };
            self.label_row(items, y, t(Msg::OllamaModels), None);
            let hh = self.c.para_h(F::Small, &have, x1 - x0);
            items.push(Item::Para { r: rect(x0, y + p(24.0), x1, y + p(24.0) + hh), s: have, font: F::Small, color: t_.secondary });
            y += p(24.0) + hh + p(10.0);
            match &o.pulling {
                Some((m, pct)) => {
                    items.push(Item::Text { r: rect(x0, y, x1, y + p(20.0)), s: tf(Msg::OllamaPulling, &[("model", m), ("pct", &pct.to_string())]), font: F::Small, color: t_.secondary, align: DT_LEFT });
                    items.push(Item::Progress { r: rect(x0, y + p(26.0), x1, y + p(32.0)), pct: *pct });
                    y += p(44.0);
                }
                None if !o.models.iter().any(|m| m == OLLAMA_RECOMMENDED) => {
                    let label = tf(Msg::OllamaGet, &[("model", &OLLAMA_RECOMMENDED)]);
                    let bw = self.c.text_w(F::Semi, &label) + p(28.0);
                    items.push(Item::Button { r: rect(x0, y, x0 + bw.min(x1 - x0), y + p(34.0)), s: label, style: Btn::Secondary, enabled: true, hot: Hot::OllamaPull });
                    y += p(44.0);
                }
                None => {}
            }
            if let Some(e) = &o.error {
                items.push(Item::Text { r: rect(x0, y, x1, y + p(18.0)), s: e.clone(), font: F::Small, color: DANGER, align: DT_LEFT });
                y += p(26.0);
            }
        }
        // What leaves this PC, and to whom.
        let base_url = self.collect().base_url;
        let (note, color) = match data_host(&base_url) {
            Some(host) => (tf(Msg::DataSentTo, &[("host", &host)]), if self.disclose_pending { ACCENT_TEXT } else { t_.muted }),
            None => (t(Msg::DataStaysHere).to_string(), t_.muted),
        };
        let nh = self.c.para_h(F::Small, &note, x1 - x0);
        items.push(Item::Para { r: rect(x0, y, x1, y + nh), s: note, font: F::Small, color });
        y + nh
    }

    /// A toggle row with its title and the paragraph under it. Returns where the next row starts.
    fn toggle_row(&self, items: &mut Vec<Item<Hot>>, y: i32, on: bool, hot: Hot, title: &str, why: &str) -> i32 {
        let t_ = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        items.push(Item::Toggle { r: rect(x0, y, x1, y + p(24.0)), on, hot });
        items.push(Item::Text { r: rect(x0, y, x1 - p(48.0), y + p(24.0)), s: title.into(), font: F::Semi, color: t_.text, align: DT_LEFT });
        let ph = self.c.para_h(F::Small, why, x1 - p(48.0) - x0);
        items.push(Item::Para { r: rect(x0, y + p(28.0), x1 - p(48.0), y + p(28.0) + ph), s: why.into(), font: F::Small, color: t_.muted });
        y + p(28.0) + ph + p(12.0)
    }

    fn layout_voice(&self, items: &mut Vec<Item<Hot>>, y: i32) -> i32 {
        let t_ = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        // What it is and where it stands, then the speech models to choose from.
        let (state, tone) = engine_line(ENGINE.with(Cell::get));
        self.label_row(items, y, t(Msg::OfflineVoice), Some((state, if tone == Tone::Ok { ACCENT_TEXT } else { tone.color(&t_) })));
        let what = format!("{} {}", t(Msg::VoiceAbout), t(Msg::VoicePrivate));
        let what_h = self.c.para_h(F::Small, &what, x1 - x0);
        items.push(Item::Para { r: rect(x0, y + p(24.0), x1, y + p(24.0) + what_h), s: what, font: F::Small, color: t_.muted });
        let mut y = y + p(24.0) + what_h + p(10.0);
        for (i, m) in self.models.iter().enumerate() {
            y = self.model_row(items, y, i, m) + p(8.0);
        }
        // The voice shortcut, recorded like the main hotkey.
        let y = y + p(10.0);
        let note = self.voice_note.as_ref().map(|(s, tone)| (s.clone(), tone.color(&t_)));
        self.label_row(items, y, t(Msg::VoiceShortcut), note);
        let (s, active) = match &self.recording {
            Some(partial) if self.recording_voice && partial.is_empty() => (t(Msg::HotkeyPress).to_string(), true),
            Some(partial) if self.recording_voice => (format!("{partial}+…"), true),
            _ if self.s.voice_hotkey.is_empty() => (t(Msg::HotkeyClickToSet).to_string(), false),
            _ => (self.s.voice_hotkey.clone(), false),
        };
        items.push(Item::Pick { r: rect(x0, y + p(22.0), x1, y + p(58.0)), s, active, hot: Hot::VoiceHotkey });
        let y = y + p(66.0);
        let rows = [(t(Msg::Hold), t(Msg::HoldToTalk)), (t(Msg::Tap), t(Msg::TapToTalk))];
        // The gesture column is as wide as its longest word.
        let kw = rows.iter().map(|(k, _)| self.c.text_w(F::Semi, k)).max().unwrap_or(0).max(p(44.0)) + p(12.0);
        // Each explanation wraps when it is long (German, Russian…), pushing the next row down.
        let mut y = y;
        for (k, what) in rows {
            let wh = self.c.para_h(F::Label, what, x1 - x0 - kw).max(p(22.0));
            items.push(Item::Text { r: rect(x0, y, x0 + kw, y + p(22.0)), s: k.to_string(), font: F::Semi, color: ACCENT_TEXT, align: DT_LEFT });
            items.push(Item::Para { r: rect(x0 + kw, y + p(2.0), x1, y + p(2.0) + wh), s: what.to_string(), font: F::Label, color: t_.secondary });
            y += wh + p(2.0);
        }
        let main = if self.s.hotkey.is_empty() { t(Msg::FoxysHotkey).to_string() } else { self.s.hotkey.clone() };
        let more = tf(Msg::HoldingTalks, &[("key", &main)]);
        let more_h = self.c.para_h(F::Small, &more, x1 - x0);
        let y = y + p(6.0);
        items.push(Item::Para { r: rect(x0, y, x1, y + more_h), s: more, font: F::Small, color: t_.muted });
        // The wake word: on/off, which phrase, how readily it is heard.
        let y = y + more_h + p(14.0);
        let mut y = self.toggle_row(items, y, self.s.wake_word, Hot::WakeWord, t(Msg::WakeWord), t(Msg::WakeWordWhy));
        if self.s.wake_word {
            self.label_row(items, y, t(Msg::WakePhrase), None);
            let mut names: Vec<&str> = WAKE_PRESETS.to_vec();
            names.push(t(Msg::WakeCustom));
            let on = if self.wake_custom {
                WAKE_PRESETS.len()
            } else {
                WAKE_PRESETS.iter().position(|p| p.eq_ignore_ascii_case(&self.s.wake_phrase)).unwrap_or(0)
            };
            items.extend(self.c.chips(x0, y + p(22.0), &names, on, Hot::WakePhrase));
            y += p(64.0);
            if self.wake_custom {
                items.push(Item::Field { r: rect(x0, y, x1, y + p(38.0)), edit: E_WAKE, button: None });
                y += p(44.0);
                if let Some((note, tone)) = wake_note(&edit_text(self.c.edits[E_WAKE])) {
                    let nh = self.c.para_h(F::Small, &note, x1 - x0);
                    items.push(Item::Para { r: rect(x0, y, x1, y + nh), s: note, font: F::Small, color: tone.color(&t_) });
                    y += nh + p(8.0);
                }
            }
            let pct = format!("{}%", self.s.wake_sensitivity);
            self.label_row(items, y, t(Msg::WakeSensitivity), Some((pct, t_.muted)));
            items.push(Item::Slider { r: rect(x0 - p(8.0), y + p(22.0), x1 + p(8.0), y + p(46.0)), value: self.s.wake_sensitivity, hot: Hot::Sensitivity });
            let hint = t(Msg::WakeSensitivityWhy);
            let hh = self.c.para_h(F::Small, hint, x1 - x0);
            items.push(Item::Para { r: rect(x0, y + p(50.0), x1, y + p(50.0) + hh), s: hint.into(), font: F::Small, color: t_.muted });
            y += p(50.0) + hh + p(14.0);
        }
        self.toggle_row(items, y, self.s.speak_replies, Hot::SpeakReplies, t(Msg::SpeakReplies), t(Msg::SpeakRepliesWhy))
    }

    /// One offline speech model: its name, languages, size and speed, and what can be done with it.
    fn model_row(&self, items: &mut Vec<Item<Hot>>, y: i32, i: usize, m: &crate::VoiceModelInfo) -> i32 {
        let t_ = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        let langs = if m.languages.len() > 6 {
            tf(Msg::LanguagesMany, &[("n", &m.languages.len().to_string())])
        } else {
            m.languages.iter().map(|l| l.to_uppercase()).collect::<Vec<_>>().join(" · ")
        };
        let speed = t([Msg::SpeedFastest, Msg::SpeedFast, Msg::SpeedSlower][usize::from(m.speed.min(2))]);
        let detail = format!("{langs}  ·  {} MB  ·  {speed}", m.mb);
        let h = p(62.0);
        let panel = rect(x0, y, x1, y + h);
        items.push(Item::Panel { r: panel });
        if m.chosen && m.downloaded {
            items.push(Item::Row { r: panel, on: true, last: false, hot: Hot::ModelUse(i) });
        }
        // The action on the right: what it is wide decides how much room the words get.
        let (ax, ay) = (panel.right - p(12.0), panel.top + p(14.0));
        let action_w = match (m.progress, m.downloaded, m.chosen) {
            (Some(pct), _, _) => {
                let bar = rect(ax - p(120.0), ay + p(14.0), ax - p(34.0), ay + p(20.0));
                items.push(Item::Progress { r: bar, pct });
                items.push(Item::Text { r: rect(bar.left, ay - p(4.0), bar.right, ay + p(12.0)), s: format!("{pct}%"), font: F::Small, color: t_.secondary, align: DT_CENTER });
                items.push(Item::Icon { r: rect(ax - p(30.0), ay + p(2.0), ax, ay + p(32.0)), glyph: Glyph::Close, hot: Hot::ModelCancel });
                p(124.0)
            }
            (None, true, true) => {
                let s = t(Msg::InUse);
                let tw = self.c.text_w(F::Semi, s);
                items.push(Item::Text { r: rect(ax - tw, ay, ax, ay + p(34.0)), s: s.into(), font: F::Semi, color: ACCENT_TEXT, align: DT_RIGHT });
                tw
            }
            (None, true, false) => {
                let s = t(Msg::UseModel);
                let bw = self.c.text_w(F::Semi, s) + p(24.0);
                let del = !m.bundled;
                let right = if del { ax - p(36.0) } else { ax };
                items.push(Item::Button { r: rect(right - bw, ay, right, ay + p(34.0)), s: s.into(), style: Btn::Secondary, enabled: true, hot: Hot::ModelUse(i) });
                if del {
                    items.push(Item::Icon { r: rect(ax - p(32.0), ay + p(2.0), ax, ay + p(32.0)), glyph: Glyph::Icon("\u{E74D}"), hot: Hot::ModelDelete(i) });
                }
                bw + if del { p(36.0) } else { 0 }
            }
            (None, false, _) => {
                let s = t(Msg::Download);
                let bw = self.c.text_w(F::Semi, s) + p(24.0);
                items.push(Item::Button { r: rect(ax - bw, ay, ax, ay + p(34.0)), s: s.into(), style: Btn::Secondary, enabled: true, hot: Hot::ModelGet(i) });
                bw
            }
        };
        let tx1 = ax - action_w - p(10.0);
        items.push(Item::Text { r: rect(panel.left + p(14.0), panel.top + p(10.0), tx1, panel.top + p(30.0)), s: m.name.clone(), font: F::Semi, color: t_.text, align: DT_LEFT | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS });
        let (line, color) = match &m.error {
            Some(e) => (e.clone(), DANGER),
            None => (detail, t_.muted),
        };
        items.push(Item::Text { r: rect(panel.left + p(14.0), panel.top + p(32.0), tx1, panel.top + p(52.0)), s: line, font: F::Small, color, align: DT_LEFT | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS });
        panel.bottom
    }

    fn layout_general(&self, items: &mut Vec<Item<Hot>>, y: i32) -> i32 {
        let t_ = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        // Language: a box that opens the list of languages, each in its own name.
        self.label_row(items, y, t(Msg::Language), None);
        let lang = i18n::from_setting(Some(&self.s.language));
        let pick = rect(x0, y + p(22.0), x1, y + p(56.0));
        items.push(Item::Pick { r: pick, s: lang_label(lang), active: self.lang_list.is_some(), hot: Hot::Language });
        items.push(Item::Icon { r: rect(pick.right - p(34.0), pick.top + p(3.0), pick.right - p(4.0), pick.bottom - p(3.0)), glyph: Glyph::Chevron, hot: Hot::Language });
        let y = y + p(66.0);
        self.label_row(items, y, t(Msg::FoxSize), None);
        let size = SIZES.iter().position(|s| *s == self.s.fox_size).unwrap_or(1);
        let sizes = [t(Msg::SizeSmall), t(Msg::SizeMedium), t(Msg::SizeLarge)];
        items.extend(self.c.chips(x0, y + p(22.0), &sizes, size, Hot::Size));
        let y = y + p(64.0);
        self.label_row(items, y, t(Msg::Theme), None);
        let themes = [t(Msg::ThemeSystem), t(Msg::ThemeDark), t(Msg::ThemeLight)];
        items.extend(self.c.chips(x0, y + p(22.0), &themes, theme_index(&self.s.theme), Hot::Theme));
        let y = y + p(64.0);
        let note = self.hotkey_note.as_ref().map(|(s, tone)| (s.clone(), tone.color(&t_)));
        self.label_row(items, y, t(Msg::Hotkey), note);
        let (s, active) = match &self.recording {
            Some(partial) if partial.is_empty() => (t(Msg::HotkeyPress).to_string(), true),
            Some(partial) => (format!("{partial}+…"), true),
            None if self.s.hotkey.is_empty() => (t(Msg::HotkeyClickToSet).to_string(), false),
            None => (self.s.hotkey.clone(), false),
        };
        items.push(Item::Pick { r: rect(x0, y + p(22.0), x1, y + p(56.0)), s, active, hot: Hot::Hotkey });
        let y = y + p(62.0);
        items.push(Item::Text { r: rect(x0, y, x1, y + p(18.0)), s: t(Msg::HotkeyGestures).into(), font: F::Small, color: t_.muted, align: DT_LEFT });
        let y = y + p(28.0);
        let y = self.toggle_row(items, y, self.s.full_access, Hot::FullAccess, t(Msg::FullAccess), t(Msg::FullAccessWhy));
        let y = self.toggle_row(items, y, self.s.shared_cursor, Hot::SharedCursor, t(Msg::SharedCursor), t(Msg::SharedCursorWhy));
        let mut y = self.toggle_row(items, y, self.s.sounds, Hot::Sounds, t(Msg::Sounds), t(Msg::SoundsWhy));
        if self.s.sounds {
            self.label_row(items, y, t(Msg::Volume), Some((format!("{}%", self.s.sound_volume), t_.muted)));
            items.push(Item::Slider { r: rect(x0 - p(8.0), y + p(22.0), x1 + p(8.0), y + p(46.0)), value: self.s.sound_volume, hot: Hot::Volume });
            y += p(56.0);
        }
        y
    }

    /// The open language list under the language box, down to `bottom` (scrolls with the wheel).
    fn lang_list_item(&self, items: &[Item<Hot>], bottom: i32) -> Option<Item<Hot>> {
        let first = self.lang_list?;
        let field = items.iter().find_map(|it| match it {
            Item::Pick { r, hot: Hot::Language, .. } => Some(*r),
            _ => None,
        })?;
        let p = |d: f64| self.c.px(d);
        let choices = lang_choices();
        let rows: Vec<String> = choices.iter().map(|&l| lang_label(l)).collect();
        let row_h = p(30.0);
        let want = rows.len() as i32 * row_h + p(8.0);
        let top = field.bottom + p(4.0);
        let r = rect(field.left, top, field.right, top + want.min(bottom - top));
        let current = i18n::from_setting(Some(&self.s.language));
        let sel = choices.iter().position(|&l| l == current);
        Some(Item::List { r, rows, sel, first, row_h, empty: String::new(), hot: Hot::LangRow })
    }

    /// Rows of the language list that fit on screen.
    fn lang_visible(&self) -> usize {
        self.items
            .iter()
            .find_map(|it| match it {
                Item::List { r, row_h, hot, .. } if hot(0) == Hot::LangRow(0) => Some(((r.bottom - r.top - self.c.px(8.0)) / (*row_h).max(1)) as usize),
                _ => None,
            })
            .unwrap_or(1)
            .max(1)
    }

    /// Preview a language choice everywhere at once (Save keeps it, Cancel goes back).
    fn choose_language(&mut self, lang: Lang) {
        self.s.language = lang.code().to_string();
        self.lang_list = None;
        if lang.resolve() != i18n::current() {
            i18n::set(lang);
            self.c.relanguage(t(Msg::SettingsTitle));
            self.connect.relanguage(&self.c);
            // The other windows have their own state, free while this one is borrowed.
            crate::popup::relanguage();
            crate::onboarding::relanguage();
            crate::tray::refresh();
        }
    }

    /// A click. Returns the EDIT to focus once the state is released.
    fn click(&mut self, hot: Hot) -> Option<HWND> {
        let mut focus = None;
        match hot {
            Hot::Close | Hot::Back | Hot::Cancel | Hot::Save | Hot::Volume | Hot::Sensitivity => {}
            Hot::Sounds => self.s.sounds = !self.s.sounds,
            Hot::SpeakReplies => self.s.speak_replies = !self.s.speak_replies,
            Hot::WakePhrase(i) => {
                if let Some(preset) = WAKE_PRESETS.get(i) {
                    self.wake_custom = false;
                    self.s.wake_phrase = preset.to_string();
                } else {
                    self.wake_custom = true;
                    focus = Some(self.c.edits[E_WAKE]);
                }
            }
            Hot::ModelUse(i) => {
                if let Some(m) = self.models.get(i) {
                    self.s.voice_model = m.id.clone();
                    for (k, other) in self.models.iter_mut().enumerate() {
                        other.chosen = k == i;
                    }
                }
            }
            Hot::ModelGet(i) | Hot::ModelDelete(i) => {
                if let Some(m) = self.models.get(i) {
                    ui::emit(FaceEvent::VoiceModel { id: m.id.clone(), download: matches!(hot, Hot::ModelGet(_)) });
                }
            }
            Hot::ModelCancel => ui::emit(FaceEvent::CancelVoiceModel),
            Hot::OllamaPull => ui::emit(FaceEvent::OllamaPull(OLLAMA_RECOMMENDED.into())),
            Hot::Tab(tab) => {
                if self.tab != tab {
                    self.scroll = 0;
                }
                self.tab = tab;
                self.connect.close_drop();
                self.recording = None;
                self.lang_list = None;
            }
            Hot::Language => {
                self.lang_list = match self.lang_list {
                    Some(_) => None,
                    // Open with the current choice in view.
                    None => {
                        let current = i18n::from_setting(Some(&self.s.language));
                        Some(lang_choices().iter().position(|&l| l == current).unwrap_or(0).saturating_sub(4))
                    }
                };
            }
            Hot::LangRow(i) => {
                if let Some(&lang) = lang_choices().get(i) {
                    self.choose_language(lang);
                }
            }
            Hot::C(ch) => {
                focus = self.connect.click(&self.c, ch).filter(|_| !matches!(ch, CHot::Row(_))).map(|i| self.c.edits[i]);
                // Another provider starts from its own default thinking effort.
                if let CHot::Provider(i) = ch
                    && i != foxy_core::providers::detect(&self.s.base_url)
                {
                    self.s.effort.clear();
                }
            }
            Hot::Effort(i) => self.s.effort = EFFORTS[i].into(),
            Hot::Size(i) => self.s.fox_size = SIZES[i],
            Hot::Theme(i) => {
                self.s.theme = THEMES[i].into();
                self.c.apply_theme(theme_for(&self.s.theme));
                // Preview on the chat too, so the change shows everywhere at once.
                crate::popup::restyle_to(theme_for(&self.s.theme));
            }
            Hot::FullAccess => self.s.full_access = !self.s.full_access,
            Hot::SharedCursor => self.s.shared_cursor = !self.s.shared_cursor,
            Hot::WakeWord => self.s.wake_word = !self.s.wake_word,
            Hot::Hotkey | Hot::VoiceHotkey => {
                self.recording = Some(String::new());
                self.recording_voice = hot == Hot::VoiceHotkey;
                if self.recording_voice {
                    self.voice_note = None;
                } else {
                    self.hotkey_note = None;
                }
                // SAFETY: keys go to our own window while recording.
                unsafe {
                    let _ = SetFocus(Some(self.c.hwnd));
                }
            }
            Hot::Test => self.connect.start_probe(&self.c),
        }
        self.relayout();
        if self.connect.dropping() {
            self.connect.keep_sel_visible(&self.c, &self.items);
            self.relayout();
        }
        focus
    }

    /// A slider follows the mouse at client x.
    fn slide(&mut self, hot: Hot, x: i32) {
        let Some(r) = self.items.iter().find_map(|it| match it {
            Item::Slider { r, hot: h, .. } if *h == hot => Some(*r),
            _ => None,
        }) else {
            return;
        };
        let (x0, x1) = (r.left + self.c.px(8.0), r.right - self.c.px(8.0));
        let v = ((x - x0) as f32 / (x1 - x0).max(1) as f32 * 100.0).round().clamp(0.0, 100.0) as u8;
        match hot {
            Hot::Volume => self.s.sound_volume = v,
            Hot::Sensitivity => self.s.wake_sensitivity = v,
            _ => return,
        }
        self.relayout();
    }

    /// A key while the hotkey recorder is active. Returns true when it was used.
    fn record(&mut self, vk: u32) -> bool {
        if self.recording.is_none() {
            return false;
        }
        let (ctrl, alt, shift) = (key_down(VK_CONTROL), key_down(VK_MENU), key_down(VK_SHIFT));
        let winkey = key_down(VK_LWIN) || key_down(VK_RWIN);
        let modifier = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN, VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT]
            .iter()
            .any(|k| k.0 as u32 == vk);
        if modifier {
            self.recording = Some(mods_label(ctrl, alt, shift, winkey));
        } else if vk == VK_ESCAPE.0 as u32 && !(ctrl || alt || shift || winkey) {
            self.recording = None;
        } else {
            self.accept(recorded_hotkey(ctrl, alt, shift, winkey, vk));
        }
        self.relayout();
        true
    }

    /// A shortcut recorded for the hotkey being recorded (or why it can't be one): keep it unless it is the other
    /// shortcut, and say whether Save is still needed.
    fn accept(&mut self, recorded: Result<String, &'static str>) {
        let voice = self.recording_voice;
        let (which, other) = if voice { (Which::Voice, &self.s.hotkey) } else { (Which::Main, &self.s.voice_hotkey) };
        let result = recorded.and_then(|label| {
            let clash = if voice { voice_hotkey_problem(other, &label) } else { voice_hotkey_problem(&label, other) };
            match clash {
                Some(why) if voice => Err(why),
                Some(_) => Err(t(Msg::HotkeyClashVoice)),
                None => Ok(label),
            }
        });
        let note = match result {
            Ok(label) => {
                self.recording = None;
                let note = (label != hotkey::current_label(which)).then(|| (t(Msg::AppliesOnSave).to_string(), Tone::Muted));
                *if voice { &mut self.s.voice_hotkey } else { &mut self.s.hotkey } = label;
                note
            }
            Err(why) => Some((why.to_string(), Tone::Bad)),
        };
        *if voice { &mut self.voice_note } else { &mut self.hotkey_note } = note;
    }

    /// Enter, Esc, Tab, Up or Down from an EDIT. Returns true when handled.
    fn form_key(&mut self, vk: u16, edit: Option<usize>) -> Option<Action> {
        if self.connect.form_key(&self.c, &self.items, vk, edit).is_some() {
            self.relayout();
            self.connect.keep_sel_visible(&self.c, &self.items);
            self.relayout();
            return Some(Action::None);
        }
        if vk == VK_RETURN.0 {
            return Some(Action::Save);
        }
        if vk == VK_ESCAPE.0 {
            if self.lang_list.take().is_some() {
                self.relayout();
                return Some(Action::None);
            }
            if self.connect.waiting() {
                self.connect.stop_wait(&self.c);
                self.connect.note = None;
                self.relayout();
                return Some(Action::None);
            }
            return Some(Action::Hide);
        }
        if vk == VK_TAB.0 {
            if self.connect.close_drop() {
                self.relayout();
            }
            if edit.is_some_and(|e| [E_BASE, E_KEY].contains(&e)) {
                self.connect.probe_if_changed(&self.c);
                self.relayout();
            }
            return Some(self.c.next_edit(edit, key_down(VK_SHIFT)).map_or(Action::None, |n| Action::Focus(self.c.edits[n])));
        }
        None
    }

    /// EN_CHANGE from EDIT `i`.
    fn changed(&mut self, i: usize) {
        self.connect.changed(&self.c, i);
        self.relayout();
        if self.connect.dropping() {
            self.connect.keep_sel_visible(&self.c, &self.items);
            self.relayout();
        }
    }
}

/// What a key or click asks for after the state is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None,
    Save,
    Hide,
    /// Focus this EDIT (done once the state is released, so its notifications arrive).
    Focus(HWND),
}

fn act(a: Option<Action>) {
    match a {
        Some(Action::Save) => save(),
        Some(Action::Hide) => hide(),
        Some(Action::Focus(e)) => focus_edit(e),
        _ => {}
    }
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT,
        WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_PAINT, WM_SETCURSOR, WM_SYSCHAR,
        WM_SYSKEYDOWN, WM_TIMER,
    };
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => ctl_color(wp, COLORS.with(Cell::get)),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            // SAFETY: standard paint cycle on our own window.
            let dc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            let done = with(|w| w.c.paint(dc, &w.items, w.hover, w.pressed, w.c.focused(), &[])).unwrap_or(false);
            // SAFETY: matches BeginPaint.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            crate::guard::report_paint(hwnd, done);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // The title (where nothing is clickable) and the edges belong to the chat window: it moves and resizes.
            let through = with(|w| {
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
                // SAFETY: valid in/out pointer, our own window.
                let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                let (x, y) = (pt.x, pt.y);
                let (cw, ch) = w.c.client();
                let b = w.c.px(6.0);
                let edge = x < b || y < b || x >= cw - b || y >= ch - b;
                edge || caption_hit(hwnd, lp, w.c.px(TITLE_H), |x, y| w.c.hit(&w.items, x, y).is_some()).is_some()
            })
            .unwrap_or(false);
            if through {
                return LRESULT(windows::Win32::UI::WindowsAndMessaging::HTTRANSPARENT as isize);
            }
            // SAFETY: default hit testing elsewhere.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        WM_TIMER if wp.0 == CONNECT_TIMER => {
            with(|w| {
                if w.connect.tick(&w.c) {
                    w.relayout();
                }
            });
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            let got = with(|w| {
                let got = w.connect.clipboard(&w.c);
                if got {
                    w.relayout();
                }
                got
            })
            .unwrap_or(false);
            if got {
                // Back to Foxy, with the key filled in.
                win::force_foreground(hwnd, None);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let code = (wp.0 >> 16) as u32;
            let id = (wp.0 & 0xFFFF).wrapping_sub(EDIT_ID);
            match code {
                EN_CHANGE if !programmatic() && id == E_WAKE => {
                    with(|w| w.relayout());
                }
                EN_CHANGE if !programmatic() => {
                    with(|w| w.changed(id));
                }
                EN_SETFOCUS => {
                    with(|w| {
                        w.recording = None;
                        w.relayout();
                    });
                }
                EN_KILLFOCUS => {
                    with(|w| {
                        if [E_BASE, E_KEY].contains(&id) && w.visible {
                            w.connect.probe_if_changed(&w.c);
                            w.relayout();
                        }
                        w.c.invalidate();
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_FORM_KEY => {
            let action = with(|w| {
                let edit = w.c.edit_index(HWND(lp.0 as *mut _));
                w.form_key(wp.0 as u16, edit)
            })
            .flatten();
            let handled = action.is_some();
            act(action);
            LRESULT(isize::from(handled))
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u32;
            let used = with(|w| w.record(vk)).unwrap_or(false);
            if used {
                return LRESULT(0);
            }
            if msg == WM_KEYDOWN {
                act(with(|w| w.form_key(vk as u16, None)).flatten());
                return LRESULT(0);
            }
            // SAFETY: default handling (Alt+F4, Alt+Space).
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_SYSCHAR if with(|w| w.recording.is_some()).unwrap_or(false) => LRESULT(0),
        WM_KILLFOCUS => {
            with(|w| {
                if w.recording.take().is_some() {
                    w.relayout();
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = client_cursor(hwnd);
            with(|w| {
                if let Some(hot) = w.sliding {
                    w.slide(hot, x);
                    return;
                }
                w.c.track_leave();
                let h = w.c.hit(&w.items, x, y);
                if h != w.hover {
                    w.hover = h;
                    w.c.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|w| {
                w.c.left();
                if w.hover.take().is_some() {
                    w.c.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = client_cursor(hwnd);
            let focus = with(|w| {
                let h = w.c.hit(&w.items, x, y);
                if w.connect.dropping() && !matches!(h, Some(Hot::C(CHot::Row(_) | CHot::Drop))) && !w.c.on_list(&w.items, x, y) {
                    w.connect.close_drop();
                    w.relayout();
                }
                if w.lang_list.is_some() && !matches!(h, Some(Hot::Language | Hot::LangRow(_))) && !w.c.on_list(&w.items, x, y) {
                    w.lang_list = None;
                    w.relayout();
                }
                if w.recording.is_some() && !matches!(h, Some(Hot::Hotkey | Hot::VoiceHotkey)) {
                    w.recording = None;
                    w.relayout();
                }
                w.pressed = w.c.hit(&w.items, x, y);
                if let Some(hot @ (Hot::Volume | Hot::Sensitivity)) = w.pressed {
                    w.sliding = Some(hot);
                    // SAFETY: our own window takes the mouse until the button is released.
                    unsafe {
                        windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
                    }
                    w.slide(hot, x);
                }
                w.c.invalidate();
                if w.pressed.is_none() { w.c.field_at(&w.items, x, y).map(|i| w.c.edits[i]) } else { None }
            })
            .flatten();
            if let Some(e) = focus {
                focus_edit(e);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = client_cursor(hwnd);
            let slid = with(|w| {
                let hot = w.sliding.take()?;
                w.pressed = None;
                // SAFETY: we took the mouse when the drag started.
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                }
                Some((hot, w.s.sound_volume))
            })
            .flatten();
            if let Some((hot, vol)) = slid {
                if hot == Hot::Volume {
                    // Hear it at the new loudness.
                    crate::sound::play_at(crate::sound::Cue::Done, vol);
                }
                return LRESULT(0);
            }
            let clicked = with(|w| {
                let h = w.c.hit(&w.items, x, y);
                let pr = w.pressed.take();
                w.c.invalidate();
                if h == pr { h } else { None }
            })
            .flatten();
            match clicked {
                Some(Hot::Close) => {
                    hide();
                    crate::popup::hide(true);
                }
                Some(Hot::Back | Hot::Cancel) => hide(),
                Some(Hot::Save) => save(),
                Some(h) => {
                    if let Some(e) = with(|w| w.click(h)).flatten() {
                        focus_edit(e);
                    }
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with(|w| {
                if let Some(first) = w.lang_list {
                    let max = lang_choices().len().saturating_sub(w.lang_visible());
                    w.lang_list = Some((first as i32 - delta.signum() * 2).clamp(0, max as i32) as usize);
                } else if w.connect.dropping() || (w.tab == Tab::Model && w.connect.picking) {
                    w.connect.wheel(&w.c, &w.items, -delta.signum() * 3);
                } else {
                    w.scroll = (w.scroll - delta * w.c.px(48.0) / 120).max(0);
                }
                w.relayout();
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (x, y) = client_cursor(hwnd);
            let hand = with(|w| w.c.hit(&w.items, x, y).is_some()).unwrap_or(false);
            if set_cursor(hand, lp) {
                return LRESULT(1);
            }
            // SAFETY: default handling (the EDITs set their own I-beam).
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_DPICHANGED => {
            with(|w| {
                w.c.dpi_changed(wp, lp);
                w.relayout();
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            hide();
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
    fn badges_stay_readable_on_both_themes() {
        for p in foxy_core::providers::PROVIDERS {
            for t in [theme::DARK, theme::LIGHT] {
                let (fill, ink, _) = badge_colors(p.color, &t);
                let (a, b) = (luminance(fill), luminance(ink));
                let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(contrast >= 2.4, "{} on {}: {contrast}", p.id, if t.dark { "dark" } else { "light" });
            }
        }
        assert!(badge_colors(0x1A1A1A, &theme::DARK).2, "a black badge gets a ring on the dark theme");
        assert!(!badge_colors(0x1A1A1A, &theme::LIGHT).2);
    }

    #[test]
    fn default_effort_follows_the_provider() {
        assert_eq!(EFFORTS[effort_index("", "https://api.anthropic.com/v1")], "medium");
        assert_eq!(EFFORTS[effort_index("", "https://api.groq.com/openai/v1")], "low");
        assert_eq!(EFFORTS[effort_index("HIGH", "https://api.groq.com/openai/v1")], "high");
    }

    #[test]
    fn hotkey_recording() {
        assert_eq!(recorded_hotkey(true, true, false, false, b'F' as u32), Ok("Ctrl+Alt+F".into()));
        assert_eq!(recorded_hotkey(false, false, true, true, 0x20), Ok("Shift+Win+Space".into()));
        assert_eq!(recorded_hotkey(false, false, false, true, 0x71), Ok("Win+F2".into()));
        assert!(recorded_hotkey(false, false, true, false, b'F' as u32).is_err());
        assert!(recorded_hotkey(true, false, false, false, 0x1B).is_err());
        assert_eq!(mods_label(true, false, true, false), "Ctrl+Shift");
    }

    #[test]
    fn notes_for_model_lists() {
        let ok = ModelList { id: 1, models: Ok(vec!["a".into(), "b".into()]), ms: 120 };
        assert_eq!(models_note(&ok), ("✓ Connected · 2 models · 120 ms".into(), Tone::Ok));
        let none = ModelList { id: 1, models: Ok(vec![]), ms: 5 };
        assert_eq!(models_note(&none), ("✓ Connected in 5 ms, no models listed: type the model id".into(), Tone::Ok));
        let bad = ModelList { id: 1, models: Err("HTTP 401: invalid key".into()), ms: 5 };
        assert_eq!(models_note(&bad), ("HTTP 401: invalid key".into(), Tone::Bad));
    }

    #[test]
    fn voice_shortcut_must_differ_from_the_hotkey() {
        assert!(voice_hotkey_problem("Shift+Win+F", "Ctrl+Alt+Space").is_none());
        assert!(voice_hotkey_problem("Ctrl+Alt+Space", "ctrl+alt+space").is_some());
        assert!(voice_hotkey_problem("Win+Shift+F", "Shift+Win+F").is_some(), "same keys in another order");
        assert!(voice_hotkey_problem("", "").is_none(), "unset shortcuts fall back to different defaults");
        assert_eq!(recorded_hotkey(true, true, false, false, 0x20), Ok("Ctrl+Alt+Space".into()));
    }

    #[test]
    fn voice_engine_lines() {
        assert_eq!(engine_line(VoiceEngine::Ready).1, Tone::Ok);
        assert_eq!(engine_line(VoiceEngine::NotDownloaded { mb: 115 }).0, "115 MB download on first use");
        assert_eq!(engine_line(VoiceEngine::Downloading { percent: 40 }).0, "Downloading… 40%");
        assert_eq!(engine_line(VoiceEngine::Unknown).1, Tone::Muted);
    }
}
