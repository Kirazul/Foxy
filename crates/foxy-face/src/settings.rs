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
use std::hash::{DefaultHasher, Hash, Hasher};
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

use crate::assets::{self, Image};
use crate::gfx::{self, RectF};
use crate::theme::{self, ACCENT, ACCENT_HOVER, ACCENT_PRESSED, DANGER, ON_ACCENT, Theme};
use crate::win::{self, Dib, Font, Monitor};
use crate::hotkey::Which;
use crate::{FaceEvent, FoxSize, ModelList, Settings, VoiceEngine, hotkey, ui};

// ---------------------------------------------------------------------------------------------------------------
// Presets (pure)
// ---------------------------------------------------------------------------------------------------------------

/// A provider preset: picking it fills the base URL and a sensible default model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Preset {
    pub name: &'static str,
    pub base: &'static str,
    pub model: &'static str,
}

/// Chat providers. The last one, Custom, keeps whatever is typed (any OpenAI-compatible endpoint).
pub(crate) const PROVIDERS: [Preset; 5] = [
    Preset { name: "Anthropic", base: "https://api.anthropic.com/v1", model: "claude-haiku-5-5" },
    Preset { name: "OpenAI", base: "https://api.openai.com/v1", model: "gpt-5-mini" },
    Preset { name: "Groq", base: "https://api.groq.com/openai/v1", model: "openai/gpt-oss-120b" },
    Preset { name: "OpenRouter", base: "https://openrouter.ai/api/v1", model: "anthropic/claude-haiku-5.5" },
    Preset { name: "Custom", base: "", model: "" },
];
pub(crate) const CUSTOM: usize = PROVIDERS.len() - 1;

fn same_url(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches('/').to_ascii_lowercase();
    !a.trim().is_empty() && norm(a) == norm(b)
}

/// Which chat preset a base URL belongs to (Custom if none).
pub(crate) fn provider_of(base: &str) -> usize {
    PROVIDERS[..CUSTOM].iter().position(|p| same_url(base, p.base)).unwrap_or(CUSTOM)
}

/// The Claude API (native Messages API, `x-api-key` auth) rather than an OpenAI-compatible endpoint.
pub(crate) fn is_claude(base: &str) -> bool {
    base.to_ascii_lowercase().contains("api.anthropic.com")
}

/// What kind of endpoint the user typed, shown next to the Base URL.
pub(crate) fn kind_label(base: &str) -> &'static str {
    if base.trim().is_empty() {
        ""
    } else if is_claude(base) {
        "Claude API"
    } else {
        "OpenAI-compatible"
    }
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

/// Models matching what is typed (case-insensitive substring), in the list's own order.
pub(crate) fn filter_models(all: &[String], query: &str) -> Vec<String> {
    let q = query.trim().to_lowercase();
    all.iter().filter(|m| q.is_empty() || m.to_lowercase().contains(&q)).cloned().collect()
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
    hotkey::same(main, voice).then_some("That is already Foxy's hotkey: pick another")
}

/// The offline engine's state as Settings › Voice shows it, and how it reads.
pub(crate) fn engine_line(e: VoiceEngine) -> (String, Tone) {
    match e {
        VoiceEngine::Ready => ("✓ Installed on this PC".into(), Tone::Ok),
        VoiceEngine::NotDownloaded { mb } => (format!("{mb} MB download on first use"), Tone::Muted),
        VoiceEngine::Downloading { percent } => (format!("Downloading… {percent}%"), Tone::Ok),
        VoiceEngine::Unknown => ("Checking…".into(), Tone::Muted),
    }
}

/// A recorded key combination as a hotkey label ("Ctrl+Alt+F"), or why it can't be one.
pub(crate) fn recorded_hotkey(ctrl: bool, alt: bool, shift: bool, win: bool, vk: u32) -> Result<String, &'static str> {
    if !(ctrl || alt || win) {
        return Err("Hold Ctrl, Alt or Win with the key");
    }
    let key = key_name(vk).ok_or("Use a letter, digit, F-key or Space")?;
    let mods = mods_label(ctrl, alt, shift, win);
    let (m, k) = hotkey::parse(&format!("{mods}+{key}")).ok_or("That shortcut can't be used")?;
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
        Ok(m) if m.is_empty() => (format!("✓ Connected in {} ms, no models listed", list.ms), Tone::Ok),
        Ok(m) => (format!("✓ {} model{} · {} ms", m.len(), if m.len() == 1 { "" } else { "s" }, list.ms), Tone::Ok),
        Err(e) => (e.clone(), Tone::Bad),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Form kit
// ---------------------------------------------------------------------------------------------------------------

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
        let cls = ui::register_class(class, proc);
        let hwnd = ui::create(&cls, WS_EX_APPWINDOW, WS_POPUP | WS_CLIPCHILDREN)?;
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
        win::exclude_from_capture(hwnd);
        win::dwm_round(hwnd, false);
        let mut c = Chrome {
            hwnd,
            edits,
            dpi: 0,
            theme: theme::DARK,
            fonts: None,
            brush: HBRUSH::default(),
            colors,
            icons: [HICON::default(); 2],
            tracking: false,
        };
        c.set_icons();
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
        if dpi == self.dpi && self.fonts.is_some() {
            return;
        }
        self.dpi = dpi;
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
                Item::List { r, rows, first, row_h, hot, .. } => {
                    if inside(r, x, y) {
                        let i = first + ((y - r.top - self.px(4.0)).max(0) / (*row_h).max(1)) as usize;
                        return (i < rows.len()).then(|| hot(i));
                    }
                }
                Item::Segment { r, hot, .. }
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
    ) {
        let (w, h) = self.client();
        let (Some(fonts), Some(mut dib)) = (self.fonts.as_ref(), Dib::new(w, h)) else { return };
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
        unsafe {
            let _ = BitBlt(dc, 0, 0, w, h, Some(dib.dc), 0, 0, SRCCOPY);
        }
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

const SIZE: (f64, f64) = (460.0, 608.0);
const TITLE_H: f64 = 56.0;

/// EDIT children, in tab order.
const E_BASE: usize = 0;
const E_KEY: usize = 1;
const E_MODEL: usize = 2;
const PASSWORDS: [bool; 3] = [false, true, false];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Model,
    Voice,
    General,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hot {
    Close,
    Tab(Tab),
    Provider(usize),
    Effort(usize),
    Size(usize),
    Theme(usize),
    FullAccess,
    SharedCursor,
    WakeWord,
    /// Show/hide the key.
    Reveal,
    /// Open the model list.
    Drop,
    Row(usize),
    Hotkey,
    VoiceHotkey,
    Test,
    Cancel,
    Save,
}

/// The open model list.
struct DropList {
    filter: String,
    sel: Option<usize>,
    first: usize,
}

struct Window {
    c: Chrome,
    visible: bool,
    tab: Tab,
    s: Settings,
    provider: usize,
    reveal: bool,
    found: Vec<String>,
    note: Option<(String, Tone)>,
    probe: u32,
    probed: u64,
    drop: Option<DropList>,
    recording: Option<String>,
    /// The recorder is for the voice shortcut (Voice tab), not Foxy's hotkey.
    recording_voice: bool,
    hotkey_note: Option<(String, Tone)>,
    voice_note: Option<(String, Tone)>,
    hover: Option<Hot>,
    pressed: Option<Hot>,
    items: Vec<Item<Hot>>,
    prev_fg: HWND,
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

pub fn init() -> anyhow::Result<()> {
    let c = Chrome::new("FoxyFaceSettings", "Foxy settings", Some(settings_proc), &PASSWORDS, &COLORS)?;
    STATE.with(|s| {
        *s.borrow_mut() = Some(Window {
            c,
            visible: false,
            tab: Tab::Model,
            s: Settings::default(),
            provider: 0,
            reveal: false,
            found: Vec::new(),
            note: None,
            probe: 0,
            probed: 0,
            drop: None,
            recording: None,
            recording_voice: false,
            hotkey_note: None,
            voice_note: None,
            hover: None,
            pressed: None,
            items: Vec::new(),
            prev_fg: HWND::default(),
        })
    });
    Ok(())
}

pub fn destroy() {
    with(|w| w.c.destroy());
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Open the window with `s` (or just bring it forward if it is already open).
pub fn show(s: Settings) {
    let open = with(|w| {
        if w.visible {
            return (w.c.hwnd, None);
        }
        let fg = win::foreground();
        if fg != w.c.hwnd {
            w.prev_fg = fg;
        }
        w.load(s);
        w.c.apply_theme(theme_for(&w.s.theme));
        w.c.show_centered(SIZE);
        w.visible = true;
        w.relayout();
        let first = if w.s.has_key { None } else { Some(E_KEY) };
        if w.s.has_key {
            w.start_probe();
        }
        (w.c.hwnd, first.map(|i| w.c.edits[i]))
    });
    if let Some((hwnd, focus)) = open {
        win::force_foreground(hwnd, focus);
    }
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
        if !w.visible {
            w.c.apply_theme(theme_for(&w.s.theme));
            w.c.show_centered(SIZE);
            w.visible = true;
        }
        w.relayout();
        w.c.hwnd
    });
    if let Some(hwnd) = open {
        win::force_foreground(hwnd, None);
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
        if !w.visible || list.id != w.probe {
            return;
        }
        w.found = list.models.clone().unwrap_or_default();
        w.note = Some(models_note(list));
        w.relayout();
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

/// Close without saving: the chat goes back to the saved theme if the user was previewing another one.
fn hide() {
    close();
    crate::popup::restyle();
}

fn close() {
    let prev = with(|w| {
        if !w.visible {
            return None;
        }
        w.visible = false;
        w.drop = None;
        w.recording = None;
        w.hover = None;
        w.pressed = None;
        // Typed keys are not kept around once the window closes.
        set_text(w.c.edits[E_KEY], "");
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(w.c.hwnd, SW_HIDE);
        }
        Some(w.prev_fg)
    })
    .flatten();
    if let Some(prev) = prev {
        win::restore_foreground(prev);
    }
}

fn save() {
    let s = with(|w| w.validated()).flatten();
    if let Some(s) = s {
        ui::emit(FaceEvent::SaveSettings(s));
        // The chat already shows the chosen theme (live preview), and the app re-applies it once saved.
        close();
    }
}

impl Window {
    fn load(&mut self, s: Settings) {
        let e = &self.c.edits;
        set_text(e[E_BASE], &s.base_url);
        set_text(e[E_MODEL], &s.model);
        set_text(e[E_KEY], "");
        set_cue(e[E_BASE], "https://…/v1");
        set_cue(e[E_MODEL], "Model id");
        set_cue(e[E_KEY], if s.has_key { "•••••••• saved — type to replace" } else { "Paste your API key" });
        self.reveal = false;
        reveal(e[E_KEY], false);
        self.provider = provider_of(&s.base_url);
        self.tab = Tab::Model;
        self.found = Vec::new();
        self.note = None;
        self.drop = None;
        self.recording = None;
        self.hotkey_note = None;
        self.voice_note = None;
        self.probed = 0;
        self.s = s;
    }

    fn text(&self, i: usize) -> String {
        edit_text(self.c.edits[i]).trim().to_string()
    }

    /// The window's values as Settings (typed keys included, once).
    fn collect(&self) -> Settings {
        let typed = |i: usize| Some(self.text(i)).filter(|k| !k.is_empty());
        Settings {
            base_url: self.text(E_BASE).trim_end_matches('/').to_string(),
            model: self.text(E_MODEL),
            new_key: typed(E_KEY),
            ..self.s.clone()
        }
    }

    /// [`Window::collect`], or None after pointing at what is wrong.
    fn validated(&mut self) -> Option<Settings> {
        let s = self.collect();
        let bad_url = |u: &str| !(u.starts_with("https://") || u.starts_with("http://"));
        if bad_url(&s.base_url) {
            self.tab = Tab::Model;
            self.note = Some(("Base URL must start with https://".into(), Tone::Bad));
            self.relayout();
            self.c.focus(E_BASE);
            return None;
        }
        if let Some(why) = voice_hotkey_problem(&s.hotkey, &s.voice_hotkey) {
            self.tab = Tab::Voice;
            self.voice_note = Some((why.into(), Tone::Bad));
            self.relayout();
            return None;
        }
        Some(s)
    }

    /// Ask the app to list the models at the endpoints as typed now.
    fn start_probe(&mut self) {
        let s = self.collect();
        if !s.has_key && s.new_key.is_none() {
            self.note = Some(("Add an API key to see the models".into(), Tone::Muted));
            self.relayout();
            return;
        }
        self.probe = next_probe();
        self.probed = signature(&s);
        self.note = Some(("Checking…".to_string(), Tone::Muted));
        ui::emit(FaceEvent::ProbeModels { id: self.probe, settings: s });
        self.relayout();
    }

    /// Probe again only if an endpoint or key changed since the last probe.
    fn probe_if_changed(&mut self) {
        let s = self.collect();
        if signature(&s) != self.probed && (s.has_key || s.new_key.is_some()) {
            self.start_probe();
        }
    }

    fn pick_provider(&mut self, i: usize) {
        self.provider = i;
        let p = PROVIDERS[i];
        if i != CUSTOM {
            set_text(self.c.edits[E_BASE], p.base);
            set_text(self.c.edits[E_MODEL], p.model);
            self.s.effort.clear();
            self.found.clear();
            self.start_probe();
        } else {
            self.c.focus(E_BASE);
        }
        self.relayout();
    }

    fn rows(&self) -> Vec<String> {
        self.drop.as_ref().map(|d| filter_models(&self.found, &d.filter)).unwrap_or_default()
    }

    fn open_drop(&mut self, filter: String) {
        let current = self.text(E_MODEL);
        let mut d = DropList { filter, sel: None, first: 0 };
        let rows = filter_models(&self.found, &d.filter);
        d.sel = rows.iter().position(|m| *m == current).or(if d.filter.is_empty() { None } else { Some(0) });
        if rows.is_empty() {
            d.sel = None;
        }
        self.drop = Some(d);
        self.relayout();
        self.keep_sel_visible();
        self.c.focus(E_MODEL);
    }

    fn close_drop(&mut self) {
        if self.drop.take().is_some() {
            self.relayout();
        }
    }

    fn pick_row(&mut self, i: usize) {
        let rows = self.rows();
        if let (Some(m), true) = (rows.get(i), self.drop.is_some()) {
            let e = self.c.edits[E_MODEL];
            set_text(e, m);
            // SAFETY: caret to the end of our own EDIT.
            unsafe { SendMessageW(e, EM_SETSEL, Some(WPARAM(m.len())), Some(LPARAM(m.len() as isize))) };
        }
        self.close_drop();
    }

    fn move_sel(&mut self, delta: i32) {
        let n = self.rows().len();
        if let Some(d) = self.drop.as_mut()
            && n > 0
        {
            let cur = d.sel.map_or(if delta > 0 { -1 } else { n as i32 }, |s| s as i32);
            d.sel = Some((cur + delta).clamp(0, n as i32 - 1) as usize);
        }
        self.keep_sel_visible();
        self.relayout();
    }

    fn visible_rows(&self) -> usize {
        self.items
            .iter()
            .find_map(|it| match it {
                Item::List { r, row_h, .. } => Some(((r.bottom - r.top - self.c.px(8.0)) / (*row_h).max(1)) as usize),
                _ => None,
            })
            .unwrap_or(1)
            .max(1)
    }

    fn keep_sel_visible(&mut self) {
        let vis = self.visible_rows();
        if let Some(d) = self.drop.as_mut()
            && let Some(s) = d.sel
        {
            if s < d.first {
                d.first = s;
            } else if s >= d.first + vis {
                d.first = s + 1 - vis;
            }
        }
        self.relayout();
    }

    fn scroll_drop(&mut self, rows: i32) {
        let (n, vis) = (self.rows().len(), self.visible_rows());
        if let Some(d) = self.drop.as_mut() {
            d.first = (d.first as i32 + rows).clamp(0, n.saturating_sub(vis) as i32) as usize;
        }
        self.relayout();
    }

    fn relayout(&mut self) {
        self.items = self.layout();
        let dropping = self.drop.is_some();
        self.c.sync_edits(&self.items, |i| dropping && i != E_MODEL);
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

    fn layout(&self) -> Vec<Item<Hot>> {
        let t = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, h) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        let mut items = Vec::new();
        // Title bar.
        items.push(Item::Text { r: rect(x0, 0, x1 - p(40.0), p(TITLE_H)), s: "Settings".into(), font: F::Title, color: t.text, align: DT_LEFT });
        items.push(Item::Icon { r: rect(w - p(48.0), p(12.0), w - p(16.0), p(44.0)), glyph: Glyph::Close, hot: Hot::Close });
        // Tabs.
        let tabs = rect(x0, p(TITLE_H), x1, p(TITLE_H + 36.0));
        items.push(Item::Panel { r: tabs });
        let seg_w = (tabs.right - tabs.left - p(6.0)) / 3;
        for (i, (tab, name)) in [(Tab::Model, "Model"), (Tab::Voice, "Voice"), (Tab::General, "General")].into_iter().enumerate() {
            let l = tabs.left + p(3.0) + i as i32 * seg_w;
            items.push(Item::Segment { r: rect(l, tabs.top + p(3.0), l + seg_w, tabs.bottom - p(3.0)), s: name.into(), on: self.tab == tab, hot: Hot::Tab(tab) });
        }
        let top = p(112.0);
        match self.tab {
            Tab::Model => self.layout_model(&mut items, top),
            Tab::Voice => self.layout_voice(&mut items, top),
            Tab::General => self.layout_general(&mut items, top),
        }
        // Footer.
        let fy = h - p(68.0);
        items.push(Item::Rule { r: rect(0, fy, w, fy + 1) });
        let (by, bh) = (h - p(52.0), p(36.0));
        let save = rect(x1 - p(88.0), by, x1, by + bh);
        let cancel = rect(save.left - p(8.0) - p(88.0), by, save.left - p(8.0), by + bh);
        items.push(Item::Button { r: cancel, s: "Cancel".into(), style: Btn::Secondary, enabled: true, hot: Hot::Cancel });
        items.push(Item::Button { r: save, s: "Save".into(), style: Btn::Primary, enabled: true, hot: Hot::Save });
        if self.tab == Tab::Model {
            let tw = self.c.text_w(F::Semi, "Test connection") + p(28.0);
            items.push(Item::Button { r: rect(x0, by, x0 + tw, by + bh), s: "Test connection".into(), style: Btn::Secondary, enabled: true, hot: Hot::Test });
        }
        if let Some(list) = self.list_item(&items, fy) {
            items.push(list);
        }
        items
    }

    fn note(&self) -> Option<(String, u32)> {
        self.note.as_ref().map(|(s, tone)| (s.clone(), tone.color(&self.c.theme)))
    }

    fn layout_model(&self, items: &mut Vec<Item<Hot>>, y: i32) {
        let t = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        let fh = p(38.0);
        let base = self.text(E_BASE);
        self.label_row(items, y, "Provider", None);
        let names: Vec<&str> = PROVIDERS.iter().map(|p| p.name).collect();
        items.extend(self.c.chips(x0, y + p(22.0), &names, self.provider, Hot::Provider));
        let kind = kind_label(&base);
        let y = y + p(70.0);
        self.label_row(items, y, "Base URL", (!kind.is_empty()).then(|| (kind.to_string(), if is_claude(&base) { ACCENT_TEXT } else { t.muted })));
        items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: E_BASE, button: None });
        let y = y + p(72.0);
        self.label_row(items, y, "API key", None);
        let word = if self.reveal { "Hide" } else { "Show" };
        items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: E_KEY, button: Some((Glyph::Word(word), Hot::Reveal)) });
        let y = y + p(72.0);
        self.label_row(items, y, "Model", self.note());
        items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: E_MODEL, button: Some((Glyph::Chevron, Hot::Drop)) });
        let y = y + p(72.0);
        self.label_row(items, y, "Thinking effort", None);
        items.extend(self.c.chips(x0, y + p(22.0), &["Low", "Medium", "High"], effort_index(&self.s.effort, &base), Hot::Effort));
        let y = y + p(64.0);
        let hint = "Any OpenAI-compatible endpoint works (pick Custom). Changes apply from your next request; keys stay in your Windows user environment.";
        items.push(Item::Para { r: rect(x0, y, x1, y + p(40.0)), s: hint.into(), font: F::Small, color: t.muted });
    }

    fn layout_voice(&self, items: &mut Vec<Item<Hot>>, y: i32) {
        let t = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        // What it is and where it stands, in one panel.
        let (state, tone) = engine_line(ENGINE.with(Cell::get));
        self.label_row(items, y, "Offline voice", Some((state, if tone == Tone::Ok { ACCENT_TEXT } else { tone.color(&t) })));
        let panel = rect(x0, y + p(26.0), x1, y + p(136.0));
        items.push(Item::Panel { r: panel });
        let what = "Speech recognition runs offline on this PC — free and private. English, French, German, Spanish; \
                    the language is detected automatically.";
        items.push(Item::Para { r: rect(panel.left + p(16.0), panel.top + p(14.0), panel.right - p(16.0), panel.top + p(66.0)), s: what.into(), font: F::Label, color: t.text });
        let model = "NVIDIA FastConformer · nothing you say leaves this PC";
        items.push(Item::Text { r: rect(panel.left + p(16.0), panel.bottom - p(32.0), panel.right - p(16.0), panel.bottom - p(10.0)), s: model.into(), font: F::Small, color: t.muted, align: DT_LEFT });
        // The voice shortcut, recorded like the main hotkey.
        let y = panel.bottom + p(22.0);
        let note = self.voice_note.as_ref().map(|(s, tone)| (s.clone(), tone.color(&t)));
        self.label_row(items, y, "Voice shortcut", note);
        let (s, active) = match &self.recording {
            Some(partial) if self.recording_voice && partial.is_empty() => ("Press a shortcut… (Esc cancels)".to_string(), true),
            Some(partial) if self.recording_voice => (format!("{partial}+…"), true),
            _ if self.s.voice_hotkey.is_empty() => ("Click, then press a shortcut".to_string(), false),
            _ => (self.s.voice_hotkey.clone(), false),
        };
        items.push(Item::Pick { r: rect(x0, y + p(22.0), x1, y + p(60.0)), s, active, hot: Hot::VoiceHotkey });
        let y = y + p(70.0);
        let rows = [("Hold", "Talk, and let go to send"), ("Tap", "Talk hands-free: stop talking, or tap again, to send")];
        for (i, (k, what)) in rows.iter().enumerate() {
            let ry = y + i as i32 * p(24.0);
            items.push(Item::Text { r: rect(x0, ry, x0 + p(56.0), ry + p(22.0)), s: k.to_string(), font: F::Semi, color: ACCENT_TEXT, align: DT_LEFT });
            items.push(Item::Text { r: rect(x0 + p(56.0), ry, x1, ry + p(22.0)), s: what.to_string(), font: F::Label, color: t.secondary, align: DT_LEFT });
        }
        let main = if self.s.hotkey.is_empty() { "Foxy's hotkey".to_string() } else { self.s.hotkey.clone() };
        let more = format!("Holding {main} talks too, and so does the mic button next to Send in the chat. Esc cancels.");
        items.push(Item::Para { r: rect(x0, y + p(56.0), x1, y + p(92.0)), s: more, font: F::Small, color: t.muted });
        // The wake word.
        let y = y + p(102.0);
        items.push(Item::Toggle { r: rect(x0, y, x1, y + p(24.0)), on: self.s.wake_word, hot: Hot::WakeWord });
        items.push(Item::Text { r: rect(x0, y, x1 - p(48.0), y + p(24.0)), s: "Wake word: say \u{201c}Foxy\u{201d}".into(), font: F::Semi, color: t.text, align: DT_LEFT });
        let why = "He listens for his name on this PC only. Talk while he works to pause him; say \u{201c}continue\u{201d} or \u{201c}stop\u{201d}.";
        items.push(Item::Para { r: rect(x0, y + p(28.0), x1 - p(48.0), y + p(76.0)), s: why.into(), font: F::Small, color: t.muted });
    }

    fn layout_general(&self, items: &mut Vec<Item<Hot>>, y: i32) {
        let t = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, _) = self.c.client();
        let (x0, x1) = (p(24.0), w - p(24.0));
        self.label_row(items, y, "Fox size", None);
        let size = SIZES.iter().position(|s| *s == self.s.fox_size).unwrap_or(1);
        items.extend(self.c.chips(x0, y + p(22.0), &["Small", "Medium", "Large"], size, Hot::Size));
        let y = y + p(70.0);
        self.label_row(items, y, "Theme", None);
        items.extend(self.c.chips(x0, y + p(22.0), &["System", "Dark", "Light"], theme_index(&self.s.theme), Hot::Theme));
        let y = y + p(70.0);
        let note = self.hotkey_note.as_ref().map(|(s, tone)| (s.clone(), tone.color(&t)));
        self.label_row(items, y, "Hotkey", note);
        let (s, active) = match &self.recording {
            Some(partial) if partial.is_empty() => ("Press a shortcut… (Esc cancels)".to_string(), true),
            Some(partial) => (format!("{partial}+…"), true),
            None if self.s.hotkey.is_empty() => ("Click, then press a shortcut".to_string(), false),
            None => (self.s.hotkey.clone(), false),
        };
        items.push(Item::Pick { r: rect(x0, y + p(22.0), x1, y + p(60.0)), s, active, hot: Hot::Hotkey });
        let y = y + p(66.0);
        let tip = "Tap: quick bar · Double-tap: full chat · Hold: talk";
        items.push(Item::Text { r: rect(x0, y, x1, y + p(18.0)), s: tip.into(), font: F::Small, color: t.muted, align: DT_LEFT });
        let y = y + p(32.0);
        items.push(Item::Toggle { r: rect(x0, y, x1, y + p(24.0)), on: self.s.full_access, hot: Hot::FullAccess });
        items.push(Item::Text { r: rect(x0, y, x1 - p(48.0), y + p(24.0)), s: "Full access".into(), font: F::Semi, color: t.text, align: DT_LEFT });
        let why = "Risky steps run without asking. They are still logged, a click, Esc or Stop still stops Foxy, and hard blocks stay.";
        items.push(Item::Para { r: rect(x0, y + p(28.0), x1 - p(48.0), y + p(66.0)), s: why.into(), font: F::Small, color: t.muted });
        let y = y + p(76.0);
        items.push(Item::Toggle { r: rect(x0, y, x1, y + p(24.0)), on: self.s.shared_cursor, hot: Hot::SharedCursor });
        items.push(Item::Text { r: rect(x0, y, x1 - p(48.0), y + p(24.0)), s: "Shared cursor".into(), font: F::Semi, color: t.text, align: DT_LEFT });
        let why = "Foxy uses his own pointer: move, scroll and type freely. A click or Esc stops him.";
        items.push(Item::Para { r: rect(x0, y + p(28.0), x1 - p(48.0), y + p(66.0)), s: why.into(), font: F::Small, color: t.muted });
    }

    /// The model list under (or above) its field, filling the space it has.
    fn list_item(&self, items: &[Item<Hot>], footer: i32) -> Option<Item<Hot>> {
        let d = self.drop.as_ref()?;
        let field = items.iter().find_map(|it| match it {
            Item::Field { r, edit: e, .. } if *e == E_MODEL => Some(*r),
            _ => None,
        })?;
        let p = |x: f64| self.c.px(x);
        let rows = self.rows();
        let row_h = p(30.0);
        let want = (rows.len().max(2) as i32) * row_h + p(8.0);
        let below = footer - p(8.0) - (field.bottom + p(4.0));
        let above = field.top - p(4.0) - p(104.0);
        let r = if want <= below || below >= above {
            rect(field.left, field.bottom + p(4.0), field.right, field.bottom + p(4.0) + want.min(below))
        } else {
            let hgt = want.min(above);
            rect(field.left, field.top - p(4.0) - hgt, field.right, field.top - p(4.0))
        };
        let empty = if self.found.is_empty() {
            "No models listed yet. Check the key, then press Test connection. You can also type a model id."
        } else {
            "No model matches. Keep typing to use it anyway."
        };
        Some(Item::List { r, rows, sel: d.sel, first: d.first, row_h, empty: empty.into(), hot: Hot::Row })
    }

    fn click(&mut self, hot: Hot) {
        match hot {
            Hot::Close | Hot::Cancel | Hot::Save | Hot::Row(_) => {}
            Hot::Tab(t) => {
                self.tab = t;
                self.drop = None;
                self.recording = None;
                self.relayout();
            }
            Hot::Provider(i) => self.pick_provider(i),
            Hot::Effort(i) => {
                self.s.effort = EFFORTS[i].into();
                self.relayout();
            }
            Hot::Size(i) => {
                self.s.fox_size = SIZES[i];
                self.relayout();
            }
            Hot::Theme(i) => {
                self.s.theme = THEMES[i].into();
                self.c.apply_theme(theme_for(&self.s.theme));
                // Preview on the chat too, so the change shows everywhere at once.
                crate::popup::restyle_to(theme_for(&self.s.theme));
                self.relayout();
            }
            Hot::FullAccess => {
                self.s.full_access = !self.s.full_access;
                self.relayout();
            }
            Hot::SharedCursor => {
                self.s.shared_cursor = !self.s.shared_cursor;
                self.relayout();
            }
            Hot::WakeWord => {
                self.s.wake_word = !self.s.wake_word;
                self.relayout();
            }
            Hot::Reveal => {
                self.reveal = !self.reveal;
                reveal(self.c.edits[E_KEY], self.reveal);
                self.relayout();
            }
            Hot::Drop => {
                if self.drop.is_some() {
                    self.close_drop();
                } else {
                    self.open_drop(String::new());
                }
            }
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
                self.relayout();
            }
            Hot::Test => self.start_probe(),
        }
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
                Some(_) => Err("That is already the voice shortcut: pick another"),
                None => Ok(label),
            }
        });
        let note = match result {
            Ok(label) => {
                self.recording = None;
                let note = (label != hotkey::current_label(which)).then(|| ("Applies when you press Save".to_string(), Tone::Muted));
                *if voice { &mut self.s.voice_hotkey } else { &mut self.s.hotkey } = label;
                note
            }
            Err(why) => Some((why.to_string(), Tone::Bad)),
        };
        *if voice { &mut self.voice_note } else { &mut self.hotkey_note } = note;
    }

    /// Enter, Esc, Tab, Up or Down from an EDIT. Returns true when handled.
    fn form_key(&mut self, vk: u16, edit: Option<usize>) -> Option<Action> {
        let model_edit = edit == Some(E_MODEL);
        if vk == VK_RETURN.0 {
            if let Some(d) = self.drop.as_ref() {
                if let Some(s) = d.sel {
                    self.pick_row(s);
                } else {
                    self.close_drop();
                }
                return Some(Action::None);
            }
            return Some(Action::Save);
        }
        if vk == VK_ESCAPE.0 {
            if self.drop.is_some() {
                self.close_drop();
                return Some(Action::None);
            }
            return Some(Action::Hide);
        }
        if vk == VK_TAB.0 {
            self.close_drop();
            if edit.is_some_and(|e| [E_BASE, E_KEY].contains(&e)) {
                self.probe_if_changed();
            }
            return Some(self.c.next_edit(edit, key_down(VK_SHIFT)).map_or(Action::None, |n| Action::Focus(self.c.edits[n])));
        }
        if model_edit && (vk == VK_DOWN.0 || vk == VK_UP.0) {
            if self.drop.is_none() {
                self.open_drop(String::new());
            } else {
                self.move_sel(if vk == VK_DOWN.0 { 1 } else { -1 });
            }
            return Some(Action::None);
        }
        None
    }

    /// EN_CHANGE from EDIT `i`.
    fn changed(&mut self, i: usize) {
        if i == E_MODEL {
            if !self.found.is_empty() {
                let filter = self.text(i);
                let any = !filter_models(&self.found, &filter).is_empty();
                match self.drop.as_mut() {
                    Some(d) => {
                        d.filter = filter;
                        d.first = 0;
                        d.sel = any.then_some(0);
                        self.relayout();
                    }
                    None => self.open_drop(filter),
                }
            }
        } else if i == E_BASE {
            let p = provider_of(&self.text(E_BASE));
            if p != CUSTOM || self.provider != CUSTOM {
                self.provider = p;
            }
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

/// A fingerprint of the endpoints and typed keys, to probe again only when one changed (never stored as text).
fn signature(s: &Settings) -> u64 {
    let mut h = DefaultHasher::new();
    (&s.base_url, &s.new_key).hash(&mut h);
    h.finish()
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
        WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_PAINT, WM_SETCURSOR, WM_SYSCHAR,
        WM_SYSKEYDOWN,
    };
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => ctl_color(wp, COLORS.with(Cell::get)),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            // SAFETY: standard paint cycle on our own window.
            let dc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            with(|w| w.c.paint(dc, &w.items, w.hover, w.pressed, w.c.focused(), &[]));
            // SAFETY: matches BeginPaint.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let caption = with(|w| caption_hit(hwnd, lp, w.c.px(TITLE_H), |x, y| w.c.hit(&w.items, x, y).is_some())).flatten();
            // SAFETY: default hit testing elsewhere.
            caption.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        WM_COMMAND => {
            let code = (wp.0 >> 16) as u32;
            let id = (wp.0 & 0xFFFF).wrapping_sub(EDIT_ID);
            match code {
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
                            w.probe_if_changed();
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
                if w.drop.is_some() && !matches!(h, Some(Hot::Row(_) | Hot::Drop)) && !w.c.on_list(&w.items, x, y) {
                    w.close_drop();
                }
                if w.recording.is_some() && !matches!(h, Some(Hot::Hotkey | Hot::VoiceHotkey)) {
                    w.recording = None;
                    w.relayout();
                }
                w.pressed = w.c.hit(&w.items, x, y);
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
            let clicked = with(|w| {
                let h = w.c.hit(&w.items, x, y);
                let pr = w.pressed.take();
                w.c.invalidate();
                if h == pr { h } else { None }
            })
            .flatten();
            match clicked {
                Some(Hot::Close | Hot::Cancel) => hide(),
                Some(Hot::Save) => save(),
                Some(Hot::Row(i)) => {
                    with(|w| w.pick_row(i));
                }
                Some(h) => {
                    with(|w| w.click(h));
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with(|w| w.scroll_drop(-delta.signum() * 3));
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
    fn presets_round_trip() {
        for (i, p) in PROVIDERS.iter().enumerate().take(CUSTOM) {
            assert_eq!(provider_of(p.base), i, "{}", p.name);
            assert_eq!(provider_of(&format!("{}/", p.base.to_uppercase())), i);
            assert!(!p.model.is_empty());
        }
        assert_eq!(provider_of("https://api.aquadevs.com/v1"), CUSTOM);
        assert_eq!(provider_of(""), CUSTOM);
        assert_eq!(PROVIDERS[0].model, "claude-haiku-5-5");
    }

    #[test]
    fn endpoint_kind() {
        assert!(is_claude("https://api.anthropic.com/v1"));
        assert_eq!(kind_label("https://api.anthropic.com/v1"), "Claude API");
        assert_eq!(kind_label("https://openrouter.ai/api/v1"), "OpenAI-compatible");
        assert_eq!(kind_label("  "), "");
    }

    #[test]
    fn default_effort_follows_the_provider() {
        assert_eq!(EFFORTS[effort_index("", "https://api.anthropic.com/v1")], "medium");
        assert_eq!(EFFORTS[effort_index("", "https://api.groq.com/openai/v1")], "low");
        assert_eq!(EFFORTS[effort_index("HIGH", "https://api.groq.com/openai/v1")], "high");
    }

    #[test]
    fn model_filter_keeps_order() {
        let all: Vec<String> = ["claude-haiku-5-5", "claude-opus-5-5", "gpt-5-mini"].map(String::from).to_vec();
        assert_eq!(filter_models(&all, "CLAUDE"), vec!["claude-haiku-5-5", "claude-opus-5-5"]);
        assert_eq!(filter_models(&all, "").len(), 3);
        assert!(filter_models(&all, "llama").is_empty());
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
        assert_eq!(models_note(&ok), ("✓ 2 models · 120 ms".into(), Tone::Ok));
        let none = ModelList { id: 1, models: Ok(vec![]), ms: 5 };
        assert_eq!(models_note(&none), ("✓ Connected in 5 ms, no models listed".into(), Tone::Ok));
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

    #[test]
    fn probe_signature_tracks_endpoints_and_keys() {
        let a = Settings { base_url: "https://x/v1".into(), ..Default::default() };
        let b = Settings { new_key: Some("k".into()), ..a.clone() };
        let c = Settings { model: "other".into(), ..a.clone() };
        assert_ne!(signature(&a), signature(&b));
        assert_eq!(signature(&a), signature(&c));
    }
}
