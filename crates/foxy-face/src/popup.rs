//! The chat popup (spec 11.3), styled like Claude's desktop composer with Foxy's identity.
//!
//! - **Bar** (560×56 DIP): the quick composer: Foxy avatar, input, round mic and send buttons. One tap of the
//!   hotkey opens it; it closes after sending (Foxy answers in his own bubble).
//! - **Card** (420×560 DIP): the full chat: header (avatar, "Foxy", status, settings, close), the conversation
//!   log, composer below. A quick second tap of the hotkey (or Ctrl+Up) opens it; it stays open while Foxy works
//!   and lets clicks pass through then, so it can never get in Foxy's way.
//!
//! The mic button talks instead of typing: click, speak, click again (or just pause) to send; Esc cancels. While
//! listening it turns into an orange stop button with a ring that follows the voice level.
//!
//! Both drag from any empty area and remember where they were put (per mode, relative to the work area).
//! The window is created once and only shown/hidden, so opening is instant. The input is a real `EDIT`
//! control (IME, clipboard, undo); everything else is painted into one DIB per frame.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateSolidBrush, DT_LEFT, DT_RIGHT, DeleteObject, EndPaint, GetDC, HBRUSH, InvalidateRect,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETCUEBANNER, EM_SETMARGINS, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetParent, EC_LEFTMARGIN, EC_RIGHTMARGIN, EN_CHANGE,
    ES_AUTOHSCROLL, GWLP_WNDPROC, GetClientRect, GetCursorPos, GetWindowTextLengthW, GetWindowTextW, HMENU, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, LoadCursorW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SendMessageW, SetCursor, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WA_INACTIVE, WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_SETFONT, WNDPROC, WS_CHILD, WS_CLIPCHILDREN,
    HTCAPTION, HTCLIENT, WM_EXITSIZEMOVE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCRBUTTONDOWN, WM_NCRBUTTONUP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::PCWSTR;

use foxy_core::i18n::{self, Lang, Msg, t};

use crate::assets::{self, Image};
use crate::gfx::{self, RectF};
use crate::text::{self, Wrapped};
use crate::theme::{self, ACCENT, ACCENT_HOVER, ACCENT_PRESSED, DANGER, ON_ACCENT, Theme};
use crate::win::{self, Dib, Font, Monitor};
use crate::{FaceEvent, Mic, ui};

const BAR: (f64, f64) = (560.0, 56.0);
const CARD: (f64, f64) = (420.0, 560.0);
/// A second hotkey tap within this long after the first opens the full chat.
const DOUBLE_TAP_MS: u128 = 450;
/// Requests remembered for Up/Down recall.
const MAX_HISTORY: usize = 50;
/// Log entries kept.
const MAX_ENTRIES: usize = 300;
/// How long a voice note ("I didn't hear anything") stays in the composer.
const NOTE_FOR: Duration = Duration::from_secs(4);
/// What the status line says while listening, by how the take will end.
pub const UNTIL_CLICK: Msg = Msg::UntilClick;
pub const UNTIL_RELEASE: Msg = Msg::UntilRelease;
pub const UNTIL_TAP: Msg = Msg::UntilTap;
const LISTENING: Msg = Msg::Listening;
/// One-click starters shown in the empty full chat.
const SUGGESTIONS: [Msg; 4] = [Msg::Suggest1, Msg::Suggest2, Msg::Suggest3, Msg::Suggest4];

/// How a log line is shown, picked from its prefix (see [`crate::FaceCmd::Log`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// "you: " or "> ": the user's request, in a raised box.
    User,
    /// "foxy: ": Foxy talking, in the serif voice.
    Foxy,
    /// "✓ " / "ok: ": a result that worked.
    Ok,
    /// "✗ " / "error: ": a result that failed.
    Fail,
    /// "? ": an approval request.
    Ask,
    /// Anything else ("· " optional): a step.
    Step,
}

fn classify(line: &str) -> (Kind, String) {
    let l = line.trim();
    let strip = |p: &str| l.get(p.len()..).map(|s| s.trim().to_string());
    let lower = l.to_lowercase();
    for (p, k) in [
        ("you:", Kind::User),
        (">", Kind::User),
        ("foxy:", Kind::Foxy),
        ("✓", Kind::Ok),
        ("ok:", Kind::Ok),
        ("✗", Kind::Fail),
        ("error:", Kind::Fail),
        ("?", Kind::Ask),
        ("·", Kind::Step),
        ("- ", Kind::Step),
        ("• ", Kind::Step),
    ] {
        if lower.starts_with(p) {
            return (k, strip(p).unwrap_or_default());
        }
    }
    (Kind::Step, l.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hot {
    Send,
    Mic,
    Stop,
    Settings,
    Close,
    Suggestion(usize),
}

struct Fonts {
    ui: Font,
    semi: Font,
    label: Font,
    serif: Font,
    icons: Font,
    /// The mic and stop glyphs.
    glyph: Font,
}

/// Where things are, in client pixels.
#[derive(Default, Clone, Copy)]
struct Rects {
    w: i32,
    h: i32,
    composer: RECT,
    avatar: (i32, i32, i32),
    send: (f32, f32, f32),
    mic: (f32, f32, f32),
    stop: Option<RECT>,
    status: Option<RECT>,
    edit: RECT,
    log: Option<RECT>,
    header: Option<RECT>,
    settings: Option<RECT>,
    close: Option<RECT>,
}

struct Popup {
    hwnd: HWND,
    edit: HWND,
    dpi: u32,
    fonts: Option<Fonts>,
    theme: Theme,
    brush: HBRUSH,
    card: bool,
    busy: bool,
    mic: Mic,
    /// The status line while listening ([`UNTIL_CLICK`], …).
    until: Msg,
    /// The language the fonts were made for.
    font_lang: Lang,
    /// A voice note and when it arrived.
    note: Option<(String, Instant)>,
    /// The level ring's radius share, 0..1, eased towards the live level.
    level: f32,
    visible: bool,
    has_text: bool,
    prev_fg: HWND,
    mon: Option<Monitor>,
    entries: VecDeque<(Kind, String)>,
    /// Pixels scrolled up from the newest line.
    scroll: i32,
    /// The furthest the log can scroll up, as of the last paint (so the wheel never scrolls into empty space).
    scroll_max: Cell<i32>,
    avatar: Option<(i32, Image)>,
    rects: Rects,
    hover: Option<Hot>,
    pressed: Option<Hot>,
    cue_native: bool,
    pulse_since: Instant,
    /// Sent requests, oldest first, and the recall position while browsing them with Up/Down.
    history: Vec<String>,
    recall: Option<usize>,
    /// When the hotkey was last tapped (double-tap detection).
    last_tap: Option<Instant>,
    /// Clicks pass through the card while Foxy works.
    click_through: bool,
    /// The empty-state mascot and the suggestion chips (client rects), laid out when painted.
    hero: Option<(i32, Image)>,
    /// Foxy's avatar beside his replies.
    chat_avatar: Option<Image>,
    chips: Vec<RECT>,
}

thread_local! {
    static STATE: RefCell<Option<Popup>> = const { RefCell::new(None) };
    /// Edit colours, readable while the state is borrowed (WM_CTLCOLOREDIT arrives synchronously).
    static EDIT_COLORS: Cell<(u32, u32, isize)> = const { Cell::new((0xFAF9F5, 0x30302E, 0)) };
    static EDIT_PROC: Cell<isize> = const { Cell::new(0) };
    static CUE_MANUAL: Cell<bool> = const { Cell::new(false) };
    /// Suggestion chip rects from the last paint (painting borrows the popup immutably).
    static CHIPS: RefCell<Vec<RECT>> = const { RefCell::new(Vec::new()) };
}

/// The live microphone level (f32 bits), set from the app's thread.
static LEVEL: AtomicU32 = AtomicU32::new(0);
/// The chat is on screen (see [`chat_open`]).
static OPEN: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Popup) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn init() -> anyhow::Result<()> {
    let cls = ui::register_class("FoxyFacePopup", Some(popup_proc));
    let hwnd = ui::create(&cls, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, WS_POPUP | WS_CLIPCHILDREN)?;
    let edit_cls = win::wide("EDIT");
    // SAFETY: a child EDIT of our popup; its proc is subclassed below and restored when the popup is destroyed.
    let edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            10,
            10,
            Some(hwnd),
            Some(HMENU(1 as _)),
            Some(win::hinstance()),
            None,
        )
    }?;
    // SAFETY: replacing the EDIT's window proc with ours; the original is kept and called for everything else.
    let orig = unsafe { SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as isize) };
    EDIT_PROC.with(|p| p.set(orig));
    let cue = win::wide(t(Msg::ChatCue));
    // SAFETY: EM_SETCUEBANNER copies the string; it is only supported by common controls v6.
    let cue_native = unsafe { SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize))) }.0 != 0;
    CUE_MANUAL.with(|c| c.set(!cue_native));
    win::exclude_from_capture(hwnd);
    win::dwm_round(hwnd, false);
    win::dwm_backdrop(hwnd, 3);
    STATE.with(|s| {
        *s.borrow_mut() = Some(Popup {
            hwnd,
            edit,
            dpi: 0,
            fonts: None,
            theme: theme::DARK,
            brush: HBRUSH::default(),
            card: false,
            busy: false,
            mic: Mic::Off,
            until: LISTENING,
            font_lang: win::font_key(),
            note: None,
            level: 0.0,
            visible: false,
            has_text: false,
            prev_fg: HWND::default(),
            mon: None,
            entries: VecDeque::new(),
            scroll: 0,
            scroll_max: Cell::new(0),
            avatar: None,
            rects: Rects::default(),
            hover: None,
            pressed: None,
            cue_native,
            pulse_since: Instant::now(),
            history: Vec::new(),
            recall: None,
            last_tap: None,
            click_through: false,
            hero: None,
            chat_avatar: None,
            chips: Vec::new(),
        })
    });
    // Warm up fonts and layout for the primary monitor so the first open is instant.
    with(|p| {
        p.apply_theme(theme::current());
        p.apply_dpi(Monitor::at_cursor().dpi);
    });
    Ok(())
}

pub fn destroy() {
    let handles = with(|p| (p.hwnd, p.edit, p.brush));
    if let Some((hwnd, edit, brush)) = handles {
        // SAFETY: restore the EDIT's own proc, then destroy our windows and brush.
        unsafe {
            let orig = EDIT_PROC.with(Cell::get);
            if orig != 0 {
                SetWindowLongPtrW(edit, GWLP_WNDPROC, orig);
            }
            let _ = DestroyWindow(hwnd);
            if !brush.is_invalid() {
                let _ = DeleteObject(brush.into());
            }
        }
    }
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// The interface language changed: new cue, new fonts (the face depends on the language), new words.
pub fn relanguage() {
    with(|p| {
        let cue = win::wide(t(Msg::ChatCue));
        // SAFETY: EM_SETCUEBANNER copies the string.
        unsafe { SendMessageW(p.edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize))) };
        if p.dpi != 0 {
            p.apply_dpi(p.dpi);
        }
        p.layout();
        p.invalidate();
    });
}

/// Re-read the theme (Settings changed it, or Windows switched light/dark) and repaint if it differs.
pub fn restyle() {
    restyle_to(theme::current());
}

/// Show the chat in theme `t` (Settings previews a theme before it is saved).
pub fn restyle_to(t: Theme) {
    with(|p| {
        if p.theme != t {
            p.apply_theme(t);
            p.layout();
            p.invalidate();
        }
    });
}

pub fn is_visible() -> bool {
    with(|p| p.visible).unwrap_or(false)
}

/// Show the quick bar on the monitor with the cursor and focus the input (the full chat stays as it is if it is
/// already open).
pub fn show(listening: bool) {
    open(listening, false);
}

/// A key or the wake word started a take. The chat says [`LISTENING`] (until [`until`] says more) if it is open;
/// it never opens for this: with the chat closed, Foxy listens from the screen edge (see `ui::mic`).
pub fn listen() {
    with(|p| p.until = LISTENING);
}

/// The chat is on screen. Readable from any thread.
pub fn chat_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

/// A task is running (the chat shows Stop).
pub fn is_busy() -> bool {
    with(|p| p.busy).unwrap_or(false)
}

/// The live level as a 0..1 share (for the level ring and the bubble's bars).
pub(crate) fn level_share() -> f32 {
    ring_share(f32::from_bits(LEVEL.load(Ordering::Relaxed)))
}

/// Open the full chat.
pub fn show_card() {
    open(false, true);
}

/// The hotkey was tapped: closed → quick bar; a second tap soon after → full chat; otherwise close.
pub fn on_tap() {
    let (visible, card, recent) = with(|p| {
        let recent = p.last_tap.is_some_and(|t| t.elapsed().as_millis() <= DOUBLE_TAP_MS);
        p.last_tap = Some(Instant::now());
        (p.visible, p.card, recent)
    })
    .unwrap_or((false, false, false));
    match (visible, card, recent) {
        (false, _, _) => show(false),
        (true, false, true) => show_card(),
        _ => hide(true),
    }
}

fn open(listening: bool, card: bool) {
    let focus = with(|p| {
        if listening {
            p.start_listening();
        }
        if !p.visible {
            let fg = win::foreground();
            if !is_ours(fg) {
                p.prev_fg = fg;
            }
            let mon = Monitor::at_cursor();
            p.mon = Some(mon);
            p.apply_theme(theme::current());
            p.apply_dpi(mon.dpi);
            p.card = card;
            p.scroll = 0;
            p.place(true);
            p.visible = true;
            OPEN.store(true, Ordering::Relaxed);
        } else if card && !p.card {
            p.toggle_card();
        } else {
            p.layout();
            p.invalidate();
        }
        p.update_click_through();
        (p.hwnd, p.edit)
    });
    if let Some((hwnd, edit)) = focus {
        win::force_foreground(hwnd, Some(edit));
        // SAFETY: caret to the end of the input.
        unsafe {
            let n = GetWindowTextLengthW(edit).max(0) as usize;
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
        }
    }
    ui::wake();
}

/// Hide the popup; `restore` gives the foreground back to the window the user was in.
pub fn hide(restore: bool) {
    let prev = with(|p| {
        if !p.visible {
            return None;
        }
        p.visible = false;
        OPEN.store(false, Ordering::Relaxed);
        if p.mic == Mic::Listening {
            // Closing the chat while it listens drops the take.
            ui::emit(FaceEvent::VoiceCancel);
            p.mic = Mic::Off;
        }
        p.hover = None;
        p.pressed = None;
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(p.hwnd, SW_HIDE);
        }
        Some(p.prev_fg)
    })
    .flatten();
    if let (true, Some(prev)) = (restore, prev) {
        win::restore_foreground(prev);
    }
}

/// Tray click: open the full chat if hidden, close if shown.
pub fn toggle() {
    if is_visible() {
        hide(true)
    } else if !just_auto_hidden() {
        show_card()
    }
}

/// When the quick bar last closed because the user clicked elsewhere.
fn auto_hidden_at() -> &'static std::sync::Mutex<Option<Instant>> {
    static AT: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    &AT
}

/// True right after the quick bar closed on its own: a click on the tray icon first takes the focus away (which
/// closes the bar), then arrives as "toggle"; it meant "close", so it must not reopen the bar.
fn just_auto_hidden() -> bool {
    auto_hidden_at().lock().ok().and_then(|g| *g).is_some_and(|t| t.elapsed() < Duration::from_millis(400))
}

/// What the microphone is doing now (as the app last said, or as a click or key just started).
pub fn mic() -> Mic {
    with(|p| p.mic).unwrap_or_default()
}

/// The mic state changed (see [`crate::FaceCmd::Mic`]).
pub fn set_mic(m: Mic) {
    with(|p| {
        if m == Mic::Listening && p.mic != Mic::Listening {
            p.start_listening();
        }
        p.mic = m;
        p.relayout();
    });
    if m == Mic::Off {
        set_level(0.0);
    }
    ui::wake();
}

/// How the running take ends, for the status line ([`UNTIL_CLICK`], [`UNTIL_RELEASE`], [`UNTIL_TAP`]).
pub fn until(how: Msg) {
    with(|p| {
        p.until = how;
        p.relayout();
    });
}

/// A short voice note in the composer (see [`crate::FaceCmd::MicNote`]).
pub fn set_note(note: &str) {
    with(|p| {
        p.note = Some((note.to_string(), Instant::now()));
        p.relayout();
    });
    ui::wake();
}

/// The live microphone level, from any thread (see [`crate::set_mic_level`]).
pub fn set_level(level: f32) {
    LEVEL.store(level.to_bits(), Ordering::Relaxed);
}

/// The mic button: start listening, or stop and send. Ignored while the last take is still being transcribed.
fn mic_click() {
    match mic() {
        Mic::Off => {
            ui::emit(FaceEvent::VoiceStart { hands_free: true });
            with(|p| p.until = UNTIL_CLICK);
            set_mic(Mic::Listening);
        }
        Mic::Listening => {
            ui::emit(FaceEvent::VoiceStop);
            set_mic(Mic::Transcribing);
        }
        Mic::Transcribing => {}
    }
}

/// Esc while listening: drop the take. Returns true when there was one.
fn cancel_listening() -> bool {
    if mic() != Mic::Listening {
        return false;
    }
    ui::emit(FaceEvent::VoiceCancel);
    set_mic(Mic::Off);
    true
}

/// The composer's voice status: what listening waits for, the transcription (or download) progress, or a recent
/// note. `None` leaves the whole width to the input.
fn status_text(mic: Mic, until: &str, note: Option<&str>) -> Option<String> {
    match mic {
        Mic::Listening => Some(until.to_string()),
        Mic::Transcribing => Some(note.unwrap_or(t(Msg::Transcribing)).to_string()),
        Mic::Off => note.map(str::to_string),
    }
}

/// How far the level ring reaches for an RMS level (speech is ~0.02–0.3): 0..1, on a square-root curve so quiet
/// voices still move it.
fn ring_share(level: f32) -> f32 {
    (level.max(0.0) / 0.2).sqrt().min(1.0)
}

/// Send what is in the input, as Enter would (a voice transcript).
pub fn send_input() {
    submit();
}

/// Put text in the input (voice transcript) and show the popup.
pub fn set_input(text: &str) {
    let edit = with(|p| p.edit);
    if let Some(edit) = edit {
        let w = win::wide(text);
        // SAFETY: our own EDIT; w is null-terminated.
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
        }
    }
    show(false);
}

/// Append a line to the conversation log.
pub fn log(line: &str) {
    with(|p| {
        let (kind, text) = classify(line);
        if text.is_empty() {
            return;
        }
        p.entries.push_back((kind, text));
        while p.entries.len() > MAX_ENTRIES {
            p.entries.pop_front();
        }
        p.scroll = 0;
        if p.visible && p.card {
            p.invalidate();
        }
    });
}

pub fn set_busy(on: bool) {
    with(|p| {
        p.busy = on;
        p.update_click_through();
        if p.visible {
            p.layout();
            p.invalidate();
        }
    });
}

/// Animate the mic button (pulse, level ring, spinner) and let a voice note expire. Returns true while it needs
/// frames.
pub fn tick() -> bool {
    with(|p| {
        if !p.visible {
            return false;
        }
        let mut more = false;
        if p.mic != Mic::Off {
            let target = ring_share(f32::from_bits(LEVEL.load(Ordering::Relaxed)));
            // Quick to rise, slower to fall, like a VU meter.
            p.level += (target - p.level) * if target > p.level { 0.5 } else { 0.15 };
            let (cx, cy, r) = p.rects.mic;
            let pad = r + p.px(10.0) as f32;
            let rc = RECT { left: (cx - pad) as i32, top: (cy - pad) as i32, right: (cx + pad) as i32 + 1, bottom: (cy + pad) as i32 + 1 };
            // SAFETY: our own window.
            unsafe {
                let _ = InvalidateRect(Some(p.hwnd), Some(&rc), false);
            };
            more = true;
        }
        if p.mic == Mic::Off && p.note.as_ref().is_some_and(|(_, t)| t.elapsed() >= NOTE_FOR) {
            p.note = None;
            p.relayout();
        }
        more || p.note.is_some()
    })
    .unwrap_or(false)
}

fn is_ours(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    // SAFETY: plain query; a stale handle returns 0.
    let pid = {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid
    };
    pid == std::process::id()
}

fn submit() {
    let sent = with(|p| {
        let text = edit_text(p.edit);
        let text = text.trim().to_string();
        if text.is_empty() {
            return None;
        }
        // SAFETY: clearing our own EDIT.
        unsafe {
            let _ = SetWindowTextW(p.edit, PCWSTR(win::wide("").as_ptr()));
        }
        p.recall = None;
        if p.history.last() != Some(&text) {
            p.history.push(text.clone());
            if p.history.len() > MAX_HISTORY {
                p.history.remove(0);
            }
        }
        if text.eq_ignore_ascii_case("/clear") {
            p.entries.clear();
            p.scroll = 0;
            p.invalidate();
            return Some((text, true, p.card));
        }
        p.scroll = 0;
        Some((text, false, p.card))
    })
    .flatten();
    match sent {
        Some((_, true, _)) => {}
        // The full chat stays open to show progress; the quick bar gets out of the way.
        Some((text, false, card)) => {
            ui::emit(FaceEvent::Submit(text));
            if !card {
                hide(true);
            }
        }
        None => {}
    }
}

/// Up/Down in the input: walk through earlier requests.
fn recall(older: bool) {
    with(|p| {
        if p.history.is_empty() {
            return;
        }
        let next = match (p.recall, older) {
            (None, true) => Some(p.history.len() - 1),
            (None, false) => None,
            (Some(0), true) => Some(0),
            (Some(i), true) => Some(i - 1),
            (Some(i), false) if i + 1 < p.history.len() => Some(i + 1),
            (Some(_), false) => None,
        };
        p.recall = next;
        let text = next.map(|i| p.history[i].clone()).unwrap_or_default();
        let w = win::wide(&text);
        // SAFETY: our own EDIT; w is null-terminated; caret to the end.
        unsafe {
            let _ = SetWindowTextW(p.edit, PCWSTR(w.as_ptr()));
            let n = text.encode_utf16().count();
            SendMessageW(p.edit, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
        }
    });
}

fn edit_text(edit: HWND) -> String {
    // SAFETY: buffer sized from the current length.
    unsafe {
        let n = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(edit, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

impl Popup {
    fn start_listening(&mut self) {
        self.mic = Mic::Listening;
        self.pulse_since = Instant::now();
        self.note = None;
        self.level = 0.0;
    }

    /// Lay out again (the status line may have changed width) and repaint, if shown.
    fn relayout(&mut self) {
        if self.visible {
            self.layout();
            self.invalidate();
        }
    }

    /// [`status_text`] for now: a note counts while it is fresh, or for as long as a transcription runs.
    fn status(&self) -> Option<String> {
        let note = self.note.as_ref().filter(|(_, t)| self.mic == Mic::Transcribing || t.elapsed() < NOTE_FOR).map(|(n, _)| n.as_str());
        status_text(self.mic, t(self.until), note)
    }

    fn apply_theme(&mut self, t: Theme) {
        if self.theme == t && !self.brush.is_invalid() {
            return;
        }
        self.theme = t;
        // SAFETY: replace our brush; the old one is no longer selected anywhere.
        unsafe {
            if !self.brush.is_invalid() {
                let _ = DeleteObject(self.brush.into());
            }
            self.brush = CreateSolidBrush(win::rgb(t.raised));
        }
        EDIT_COLORS.with(|c| c.set((t.text, t.raised, self.brush.0 as isize)));
        win::dwm_dark(self.hwnd, t.dark);
        win::dwm_border(self.hwnd, t.border);
        // SAFETY: repaint the input in the new colours.
        unsafe {
            let _ = InvalidateRect(Some(self.edit), None, true);
        }
    }

    fn apply_dpi(&mut self, dpi: u32) {
        if dpi == self.dpi && self.fonts.is_some() && self.font_lang == win::font_key() {
            return;
        }
        self.dpi = dpi;
        self.font_lang = win::font_key();
        let fonts = Fonts {
            ui: Font::ui(14.0, 400, dpi),
            semi: Font::ui(14.0, 600, dpi),
            label: Font::ui(13.0, 400, dpi),
            serif: Font::serif(14.5, 400, dpi),
            icons: Font::icons(12.0, dpi),
            glyph: Font::icons(15.0, dpi),
        };
        // SAFETY: the EDIT copies nothing; the font outlives it because we keep it in self.fonts until replaced
        // (replacement happens after the new font is set).
        unsafe {
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(fonts.ui.0.0 as usize)), Some(LPARAM(1)));
            SendMessageW(self.edit, EM_SETMARGINS, Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)), Some(LPARAM(0)));
        }
        self.fonts = Some(fonts);
        let size = win::scale(18.0, dpi);
        let head = win::scale(20.0, dpi);
        self.avatar = assets::avatar(size).map(|a| (size, a));
        let hero = win::scale(56.0, dpi);
        self.hero = assets::avatar(hero).map(|a| (hero, a));
        self.chat_avatar = assets::avatar(win::scale(22.0, dpi));
        let _ = head;
    }

    fn px(&self, dip: f64) -> i32 {
        win::scale(dip, self.dpi)
    }

    fn size(&self) -> (i32, i32) {
        let (w, h) = if self.card { CARD } else { BAR };
        (self.px(w), self.px(h))
    }

    /// Position on the monitor: where the user last dragged this mode to (kept inside the work area), else
    /// centred with its bottom ~22% above the bottom of the work area.
    fn place(&mut self, show: bool) {
        let mon = self.mon.unwrap_or_else(Monitor::at_cursor);
        let (w, h) = self.size();
        let wa = mon.work;
        let bar_bottom = wa.y + wa.h - (wa.h as f64 * 0.22).round() as i32;
        let (x, y) = match saved_offset(self.card) {
            Some((dx, dy)) => (
                (wa.x + dx).clamp(wa.x, (wa.x + wa.w - w).max(wa.x)),
                (wa.y + dy).clamp(wa.y, (wa.y + wa.h - h).max(wa.y)),
            ),
            None => (wa.x + (wa.w - w) / 2, (bar_bottom - h).max(wa.y + self.px(8.0))),
        };
        self.layout_for(w, h);
        let flags = if show { SWP_SHOWWINDOW } else { SWP_NOACTIVATE };
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, flags);
        }
        // Moving across monitors may change the DPI under us: fix fonts and size once more.
        // SAFETY: plain query on our own window.
        let real = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(self.hwnd) };
        if real != 0 && real != self.dpi {
            self.apply_dpi(real);
            let (w, h) = self.size();
            self.layout_for(w, h);
            // SAFETY: our own window.
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y.min((wa.y + wa.h - h).max(wa.y)), w, h, SWP_NOACTIVATE);
            }
        }
        self.invalidate();
    }

    fn layout(&mut self) {
        let mut rc = RECT::default();
        // SAFETY: valid out-pointer.
        let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
        self.layout_for(rc.right, rc.bottom);
    }

    fn layout_for(&mut self, w: i32, h: i32) {
        let p = |d: f64| win::scale(d, self.dpi);
        let mut r = Rects { w, h, ..Default::default() };
        let composer = if self.card {
            let ch = p(52.0);
            RECT { left: p(12.0), top: h - p(12.0) - ch, right: w - p(12.0), bottom: h - p(12.0) }
        } else {
            RECT { left: 0, top: 0, right: w, bottom: h }
        };
        r.composer = composer;
        let cy = (composer.top + composer.bottom) / 2;
        let inset = if self.card { p(12.0) } else { p(16.0) };
        let av = p(18.0);
        r.avatar = (composer.left + inset, cy - av / 2, av);
        let send_r = p(14.0) as f32;
        let send_cx = composer.right as f32 - inset as f32 + p(2.0) as f32 - send_r;
        r.send = (send_cx, cy as f32, send_r);
        let mic_cx = send_cx - send_r - p(6.0) as f32 - send_r;
        r.mic = (mic_cx, cy as f32, send_r);
        let mut right = (mic_cx - send_r) as i32 - p(10.0);
        if let Some(status) = self.status() {
            // At most half the composer, so the input always keeps room.
            let tw = self.text_width(|f| &f.label, &status).min((composer.right - composer.left) / 2);
            r.status = Some(RECT { left: right - tw, top: cy - p(10.0), right, bottom: cy + p(10.0) });
            right -= tw + p(10.0);
        }
        // As wide as "Stop" in the interface language ("Arrêter", "Остановить"), at least the usual 56 DIP.
        let stop_w = p(56.0).max(self.text_width(|f| &f.label, t(Msg::Stop)) + p(20.0));
        if self.busy && !self.card {
            r.stop = Some(RECT { left: right - stop_w, top: cy - p(13.0), right, bottom: cy + p(13.0) });
            right -= stop_w + p(10.0);
        }
        if self.card {
            let header = RECT { left: 0, top: 0, right: w, bottom: p(52.0) };
            r.header = Some(header);
            let hy = (header.top + header.bottom) / 2;
            let b = p(30.0);
            let close = RECT { left: w - p(10.0) - b, top: hy - b / 2, right: w - p(10.0), bottom: hy + b / 2 };
            let gear = RECT { left: close.left - p(2.0) - b, top: close.top, right: close.left - p(2.0), bottom: close.bottom };
            r.close = Some(close);
            r.settings = Some(gear);
            r.log = Some(RECT { left: p(16.0), top: header.bottom, right: w - p(16.0), bottom: composer.top - p(8.0) });
        }
        let line_h = self.fonts.as_ref().map_or(p(20.0), |f| {
            let dc = Dib::new(1, 1);
            dc.map_or(p(20.0), |d| {
                let _s = text::Select::font(d.dc, f.ui.0);
                text::line_height(d.dc)
            })
        });
        let left = r.avatar.0 + av + p(10.0);
        r.edit = RECT { left, top: cy - line_h / 2, right: right.max(left + p(40.0)), bottom: cy - line_h / 2 + line_h };
        self.rects = r;
        let e = r.edit;
        // SAFETY: positioning our own child.
        unsafe {
            let _ = SetWindowPos(self.edit, None, e.left, e.top, e.right - e.left, e.bottom - e.top, SWP_NOACTIVATE);
        }
    }

    fn text_width(&self, pick: impl Fn(&Fonts) -> &Font, s: &str) -> i32 {
        let Some(f) = self.fonts.as_ref() else { return 0 };
        let Some(d) = Dib::new(1, 1) else { return 0 };
        let _s = text::Select::font(d.dc, pick(f).0);
        text::width(d.dc, s)
    }

    fn invalidate(&self) {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn toggle_card(&mut self) {
        self.card = !self.card;
        self.scroll = 0;
        self.place(false);
        self.update_click_through();
    }

    /// While Foxy works, the full chat lets every click through (it is only a log then), so it can never block
    /// a click Foxy aims at a window underneath. Any key or mouse move still stops Foxy.
    fn update_click_through(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, WS_EX_LAYERED, WS_EX_TRANSPARENT,
        };
        let want = self.busy && self.card && self.visible;
        if want == self.click_through {
            return;
        }
        self.click_through = want;
        // SAFETY: style changes on our own window.
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let bits = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, if want { ex | bits } else { ex & !bits });
            if want {
                let _ = SetLayeredWindowAttributes(self.hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
            }
        }
        self.invalidate();
    }

    /// Whether a client point may drag the window: empty areas, not the input or a button.
    fn draggable(&self, x: i32, y: i32) -> bool {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if self.hit(x, y).is_some() || inside(self.rects.edit) {
            return false;
        }
        match (self.card, self.rects.header, self.rects.log) {
            (true, Some(h), _) if inside(h) => true,
            // The log scrolls with the wheel; the composer frame around the input drags too.
            (true, _, Some(l)) if inside(l) => false,
            _ => true,
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hot> {
        let round = |(cx, cy, r): (f32, f32, f32)| ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() <= r + 2.0;
        if round(self.rects.send) {
            return Some(Hot::Send);
        }
        if self.mic != Mic::Transcribing && round(self.rects.mic) {
            return Some(Hot::Mic);
        }
        let inside = |r: Option<RECT>| r.is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom);
        if inside(self.rects.stop) {
            return Some(Hot::Stop);
        }
        if inside(self.rects.settings) {
            return Some(Hot::Settings);
        }
        if inside(self.rects.close) {
            return Some(Hot::Close);
        }
        if self.card
            && self.entries.is_empty()
            && let Some(i) = self.chips.iter().position(|c| inside(Some(*c)))
        {
            return Some(Hot::Suggestion(i));
        }
        None
    }

    fn paint(&mut self, dc: windows::Win32::Graphics::Gdi::HDC) {
        let r = self.rects;
        let Some(mut dib) = Dib::new(r.w, r.h) else { return };
        let Some(fonts) = self.fonts.as_ref() else { return };
        let t = self.theme;
        let p = |d: f64| win::scale(d, self.dpi) as f32;
        let (w, h) = (dib.w, dib.h);
        {
            let px = dib.px();
            gfx::clear(px, if self.card { t.surface } else { t.raised });
            if self.card {
                let c = r.composer;
                let rf = RectF::new(c.left as f32, c.top as f32, (c.right - c.left) as f32, (c.bottom - c.top) as f32);
                gfx::fill_round_rect(px, w, h, rf, p(12.0), t.raised, 1.0);
                gfx::stroke_round_rect(px, w, h, rf, p(12.0), 1.0, t.border, 1.0);
                if let Some(hd) = r.header {
                    gfx::fill_rect(px, w, h, 0, hd.bottom - 1, w, 1, t.border);
                }
            }
            if let Some((size, av)) = &self.avatar {
                let (x, y, _) = r.avatar;
                gfx::blit(px, w, h, av, x, y, 256);
                if let (true, Some(hd)) = (self.card, r.header) {
                    gfx::blit(px, w, h, av, p(16.0) as i32, (hd.top + hd.bottom) / 2 - size / 2, 256);
                }
            }
            // The mic first: its pulse may brush the send button, never cover it.
            self.paint_mic(px, w, h);
            // Send button.
            let (cx, cy, rad) = r.send;
            let color = match (self.has_text, self.hover, self.pressed) {
                (false, _, _) => t.muted,
                (true, _, Some(Hot::Send)) => ACCENT_PRESSED,
                (true, Some(Hot::Send), _) => ACCENT_HOVER,
                _ => ACCENT,
            };
            let alpha = if self.has_text { 1.0 } else { 0.55 };
            gfx::fill_circle(px, w, h, cx, cy, rad, color, alpha);
            let (a, s) = (p(5.0), p(1.8));
            gfx::stroke_line(px, w, h, (cx, cy + a), (cx, cy - a), s, ON_ACCENT, 1.0);
            gfx::stroke_line(px, w, h, (cx - a * 0.85, cy - a * 0.15), (cx, cy - a), s, ON_ACCENT, 1.0);
            gfx::stroke_line(px, w, h, (cx + a * 0.85, cy - a * 0.15), (cx, cy - a), s, ON_ACCENT, 1.0);
            for (rc, hot) in [(r.settings, Hot::Settings), (r.close, Hot::Close)] {
                if let (Some(b), true) = (rc, self.hover == Some(hot)) {
                    let rf = RectF::new(b.left as f32, b.top as f32, (b.right - b.left) as f32, (b.bottom - b.top) as f32);
                    gfx::fill_round_rect(px, w, h, rf, p(6.0), t.raised, 1.0);
                }
            }
            if let Some(s) = r.stop {
                let rf = RectF::new(s.left as f32, s.top as f32, (s.right - s.left) as f32, (s.bottom - s.top) as f32);
                if self.hover == Some(Hot::Stop) {
                    gfx::fill_round_rect(px, w, h, rf, p(8.0), DANGER, 0.12);
                }
                gfx::stroke_round_rect(px, w, h, rf, p(8.0), 1.0, DANGER, 1.0);
            }
        }
        let dcm = dib.dc;
        if let Some(s) = r.stop {
            text::draw_line(dcm, fonts.label.0, i18n::t(Msg::Stop), s, DANGER, windows::Win32::Graphics::Gdi::DT_CENTER);
        }
        if let (Some(l), Some(status)) = (r.status, self.status()) {
            // Orange while listening (the deeper shade on light surfaces, for contrast).
            let color = match self.mic {
                Mic::Listening if t.dark => ACCENT,
                Mic::Listening => ACCENT_PRESSED,
                _ => t.secondary,
            };
            text::draw_line(dcm, fonts.label.0, &status, l, color, DT_RIGHT);
        }
        // The mic glyph (a stop square while listening; the spinner needs none).
        let (mx, my, mr) = r.mic;
        let glyph_rc = RECT { left: (mx - mr) as i32, top: (my - mr) as i32, right: (mx + mr) as i32 + 1, bottom: (my + mr) as i32 + 1 };
        match self.mic {
            Mic::Off => {
                let color = if matches!(self.hover, Some(Hot::Mic)) { t.text } else { t.secondary };
                text::draw_line(dcm, fonts.glyph.0, "\u{E720}", glyph_rc, color, windows::Win32::Graphics::Gdi::DT_CENTER);
            }
            Mic::Listening => {
                text::draw_line(dcm, fonts.icons.0, "\u{E71A}", glyph_rc, ON_ACCENT, windows::Win32::Graphics::Gdi::DT_CENTER);
            }
            Mic::Transcribing => {}
        }
        if let Some(hd) = r.header {
            let x = (p(16.0) + p(18.0) + p(10.0)) as i32;
            let name_w = {
                let _s = text::Select::font(dcm, fonts.semi.0);
                text::width(dcm, "Foxy")
            };
            let name = RECT { left: x, top: hd.top, right: x + name_w + 2, bottom: hd.bottom };
            text::draw_line(dcm, fonts.semi.0, "Foxy", name, t.text, DT_LEFT);
            let status = match (self.mic, self.busy) {
                (Mic::Listening, _) => i18n::t(LISTENING),
                (Mic::Transcribing, _) => i18n::t(Msg::Transcribing),
                (Mic::Off, true) => i18n::t(Msg::ChatWorking),
                (Mic::Off, false) => i18n::t(Msg::ChatReady),
            };
            let right = r.settings.map_or(w - p(90.0) as i32, |g| g.left - p(6.0) as i32);
            let st = RECT { left: x + name_w + p(8.0) as i32, top: hd.top, right, bottom: hd.bottom };
            text::draw_line(dcm, fonts.label.0, status, st, t.secondary, DT_LEFT | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS);
            // Settings (gear) and close (×) glyphs from the system icon font.
            for (rc, glyph, hot) in [(r.settings, "\u{E713}", Hot::Settings), (r.close, "\u{E8BB}", Hot::Close)] {
                if let Some(rc) = rc {
                    let color = if self.hover == Some(hot) { t.text } else { t.secondary };
                    text::draw_line(dcm, fonts.icons.0, glyph, rc, color, windows::Win32::Graphics::Gdi::DT_CENTER);
                }
            }
        }
        if let Some(lr) = r.log {
            self.paint_log(&mut dib, lr);
        }
        // SAFETY: copy the finished frame to the window.
        unsafe {
            let _ = BitBlt(dc, 0, 0, w, h, Some(dib.dc), 0, 0, SRCCOPY);
        }
    }

    /// The round mic button: quiet until hovered; orange with a pulse and a level ring while listening; a spinner
    /// while the take is turned into text.
    fn paint_mic(&self, px: &mut [u32], w: i32, h: i32) {
        let (cx, cy, rad) = self.rects.mic;
        let t = self.theme;
        let p = |d: f64| win::scale(d, self.dpi) as f32;
        let hot = self.hover == Some(Hot::Mic);
        let down = hot && self.pressed == Some(Hot::Mic);
        match self.mic {
            Mic::Off => {
                if hot {
                    let fill = if down { t.border } else { theme::mix(t.raised, t.border, if self.card { 0.8 } else { 0.6 }) };
                    gfx::fill_circle(px, w, h, cx, cy, rad, fill, 1.0);
                }
            }
            Mic::Listening => {
                // A gentle breathing pulse, and a ring that follows the voice.
                let phase = (self.pulse_since.elapsed().as_millis() % 1600) as f32 / 1600.0;
                gfx::fill_circle(px, w, h, cx, cy, rad + p(7.0) * phase, ACCENT, 0.22 * (1.0 - phase));
                if self.level > 0.02 {
                    gfx::fill_circle(px, w, h, cx, cy, rad + p(1.0) + p(6.0) * self.level, ACCENT, 0.28);
                }
                let fill = if down { ACCENT_PRESSED } else if hot { ACCENT_HOVER } else { ACCENT };
                gfx::fill_circle(px, w, h, cx, cy, rad, fill, 1.0);
            }
            Mic::Transcribing => {
                // Eight dots chasing round, brightest first.
                let turn = (self.pulse_since.elapsed().as_millis() % 900) as f32 / 900.0;
                let ring = rad * 0.55;
                for i in 0..8 {
                    let a = (i as f32 / 8.0 + turn) * std::f32::consts::TAU;
                    let fade = 1.0 - i as f32 / 8.0;
                    gfx::fill_circle(px, w, h, cx + ring * a.cos(), cy + ring * a.sin(), p(1.6), ACCENT, 0.25 + 0.75 * fade);
                }
            }
        }
    }

    /// The empty full chat: Foxy, a greeting, and suggestion chips (their client rects are kept for clicks).
    fn paint_empty(&self, log: &mut Dib, lw: i32, lh: i32, lr: RECT) {
        let (Some(fonts), t) = (self.fonts.as_ref(), self.theme) else { return };
        let p = |d: f64| win::scale(d, self.dpi);
        let chip_h = p(36.0);
        let gap = p(8.0);
        let hero = self.hero.as_ref().map_or(0, |h| h.0);
        let block = hero + p(14.0) + p(24.0) + p(18.0) + SUGGESTIONS.len() as i32 * (chip_h + gap);
        let mut y = ((lh - block) / 2).max(p(8.0));
        let (bw, bh) = (log.w, log.h);
        if let Some((size, img)) = &self.hero {
            gfx::blit(log.px(), bw, bh, img, (lw - size) / 2, y, 256);
            y += size + p(14.0);
        }
        let title = RECT { left: 0, top: y, right: lw, bottom: y + p(24.0) };
        text::draw_line(log.dc, fonts.serif.0, i18n::t(Msg::ChatEmpty), title, t.text, windows::Win32::Graphics::Gdi::DT_CENTER);
        y += p(24.0) + p(18.0);
        let mut chips = Vec::new();
        for (i, s) in SUGGESTIONS.iter().enumerate() {
            let rc = RECT { left: 0, top: y, right: lw, bottom: y + chip_h };
            let rf = RectF::new(0.5, y as f32 + 0.5, lw as f32 - 1.0, chip_h as f32 - 1.0);
            let hot = self.hover == Some(Hot::Suggestion(i));
            gfx::fill_round_rect(log.px(), bw, bh, rf, p(10.0) as f32, t.raised, if hot { 1.0 } else { 0.6 });
            gfx::stroke_round_rect(log.px(), bw, bh, rf, p(10.0) as f32, 1.0, if hot { ACCENT } else { t.border }, 1.0);
            let label = RECT { left: p(14.0), top: y, right: lw - p(14.0), bottom: y + chip_h };
            text::draw_line(log.dc, fonts.label.0, i18n::t(*s), label, if hot { t.text } else { t.secondary }, DT_LEFT | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS);
            chips.push(RECT { left: rc.left + lr.left, top: rc.top + lr.top, right: rc.right + lr.left, bottom: rc.bottom + lr.top });
            y += chip_h + gap;
        }
        CHIPS.with(|c| *c.borrow_mut() = chips);
    }

    /// The conversation, bottom-aligned and scrolled: your messages in soft bubbles on the right, Foxy's replies
    /// beside his avatar, his steps as a quiet timeline, results with a badge, approvals as a highlighted card.
    fn paint_entries(&self, log: &mut Dib, lw: i32, lh: i32) {
        let (Some(fonts), t) = (self.fonts.as_ref(), self.theme) else { return };
        let p = |d: f64| win::scale(d, self.dpi);
        let gutter = p(30.0); // Foxy's column: avatar, timeline dots, badges
        let pad = (p(14.0), p(9.0)); // bubble / card padding
        let av = p(22.0);
        let avatar = self.chat_avatar.as_ref();
        // Lay out: (kind, wrapped text, height, space above).
        let mut items: Vec<(Kind, Wrapped, i32, i32)> = Vec::with_capacity(self.entries.len());
        let mut prev: Option<Kind> = None;
        for (k, s) in &self.entries {
            let (font, width) = match k {
                Kind::User => (fonts.ui.0, lw * 80 / 100 - 2 * pad.0),
                Kind::Ask => (fonts.ui.0, lw - gutter - 2 * pad.0),
                Kind::Step => (fonts.label.0, lw - gutter),
                _ => (fonts.ui.0, lw - gutter),
            };
            let wr = text::wrap(log.dc, font, s, width.max(p(40.0)));
            let h = match k {
                Kind::User | Kind::Ask => wr.h() + 2 * pad.1,
                Kind::Foxy => wr.h().max(av),
                _ => wr.h(),
            };
            let above = match (prev, k) {
                (None, _) => 0,
                (Some(Kind::Step), Kind::Step) => p(7.0),
                (Some(a), b) if a == *b && *b != Kind::User => p(10.0),
                _ => p(18.0),
            };
            items.push((*k, wr, h, above));
            prev = Some(*k);
        }
        let total: i32 = items.iter().map(|i| i.2 + i.3).sum::<i32>() + p(6.0);
        let max_scroll = (total - lh).max(0);
        self.scroll_max.set(max_scroll);
        let offset = (max_scroll - self.scroll.clamp(0, max_scroll)).max(0);
        // Top of each item.
        let mut tops = Vec::with_capacity(items.len());
        let mut y = -offset;
        for (_, _, h, above) in &items {
            y += above;
            tops.push(y);
            y += h;
        }
        let visible = |top: i32, h: i32| top + h >= 0 && top <= lh;
        let dot_x = av as f32 / 2.0;
        let (bw, bh) = (log.w, log.h);
        // Shapes first (bubbles, dots, badges, avatars), then the text on top.
        {
            let px = log.px();
            for (i, ((k, wr, h, _), top)) in items.iter().zip(&tops).enumerate() {
                if !visible(*top, *h) {
                    continue;
                }
                let (top, hf) = (*top as f32, *h as f32);
                let mid = top + wr.line_h as f32 / 2.0;
                match k {
                    Kind::User => {
                        let w = (wr.w + 2 * pad.0) as f32;
                        let r = RectF::new(lw as f32 - w, top, w, hf);
                        gfx::fill_round_rect(px, bw, bh, r, p(16.0) as f32, t.raised, 1.0);
                    }
                    Kind::Foxy => {
                        if let Some(img) = avatar {
                            gfx::blit(px, bw, bh, img, 0, top as i32, 256);
                        }
                    }
                    Kind::Step => {
                        // Join consecutive steps with a hairline so they read as one run of work.
                        if i + 1 < items.len() && items[i + 1].0 == Kind::Step {
                            let next_mid = tops[i + 1] as f32 + items[i + 1].1.line_h as f32 / 2.0;
                            let line = RectF::new(dot_x - 0.5, mid, 1.0, next_mid - mid);
                            gfx::fill_round_rect(px, bw, bh, line, 0.5, t.border, 1.0);
                        }
                        gfx::fill_circle(px, bw, bh, dot_x, mid, p(3.0) as f32, t.muted, 1.0);
                    }
                    Kind::Ok | Kind::Fail => {
                        let c = if *k == Kind::Ok { ACCENT } else { DANGER };
                        gfx::fill_circle(px, bw, bh, dot_x, mid, p(8.0) as f32, c, 1.0);
                    }
                    Kind::Ask => {
                        let r = RectF::new(gutter as f32, top, (lw - gutter) as f32, hf);
                        gfx::fill_round_rect(px, bw, bh, r, p(12.0) as f32, ACCENT, 0.10);
                        gfx::stroke_round_rect(px, bw, bh, r, p(12.0) as f32, 1.0, ACCENT, 0.55);
                        gfx::fill_circle(px, bw, bh, dot_x, mid + pad.1 as f32, p(8.0) as f32, ACCENT, 1.0);
                    }
                }
            }
        }
        use windows::Win32::Graphics::Gdi::{DT_CENTER, DT_SINGLELINE, DT_VCENTER};
        let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        for ((k, wr, h, _), top) in items.iter().zip(&tops) {
            if !visible(*top, *h) {
                continue;
            }
            let top = *top;
            let badge = |y: i32| RECT {
                left: dot_x as i32 - p(8.0),
                top: y + wr.line_h / 2 - p(8.0),
                right: dot_x as i32 + p(8.0),
                bottom: y + wr.line_h / 2 + p(8.0),
            };
            match k {
                Kind::User => {
                    let x = lw - (wr.w + 2 * pad.0) + pad.0;
                    text::draw_wrapped(log.dc, fonts.ui.0, wr, x, top + pad.1, t.text, usize::MAX);
                }
                Kind::Foxy => {
                    let y = top + (av - wr.line_h).max(0) / 2;
                    text::draw_wrapped(log.dc, fonts.ui.0, wr, gutter, y, t.text, usize::MAX);
                }
                Kind::Step => text::draw_wrapped(log.dc, fonts.label.0, wr, gutter, top, t.secondary, usize::MAX),
                Kind::Ok | Kind::Fail => {
                    let glyph = if *k == Kind::Ok { "\u{E73E}" } else { "\u{E7BA}" };
                    text::draw_line(log.dc, fonts.icons.0, glyph, badge(top), ON_ACCENT, center);
                    text::draw_wrapped(log.dc, fonts.ui.0, wr, gutter, top, t.text, usize::MAX);
                }
                Kind::Ask => {
                    text::draw_line(log.dc, fonts.icons.0, "\u{E9CE}", badge(top + pad.1), ON_ACCENT, center);
                    text::draw_wrapped(log.dc, fonts.ui.0, wr, gutter + pad.0, top + pad.1, t.text, usize::MAX);
                }
            }
        }
    }

    fn paint_log(&self, dib: &mut Dib, lr: RECT) {
        let (lw, lh) = (lr.right - lr.left, lr.bottom - lr.top);
        let (Some(_), Some(mut log)) = (self.fonts.as_ref(), Dib::new(lw, lh)) else { return };
        gfx::clear(log.px(), self.theme.surface);
        if self.entries.is_empty() {
            self.paint_empty(&mut log, lw, lh, lr);
        } else {
            self.paint_entries(&mut log, lw, lh);
        }
        let img = Image { w: log.w, h: log.h, px: log.px().to_vec() };
        let (w, h) = (dib.w, dib.h);
        gfx::copy(dib.px(), w, h, &img, lr.left, lr.top);
    }
}

/// Where the user dragged the bar / card to, relative to the work area's top-left (HKCU\\Software\\Foxy).
fn saved_offset(card: bool) -> Option<(i32, i32)> {
    parse_offset(&win::state_get(if card { "ChatPosition" } else { "BarPosition" })?)
}

fn save_offset(card: bool, (dx, dy): (i32, i32)) {
    win::state_set(if card { "ChatPosition" } else { "BarPosition" }, &format!("{dx},{dy}"));
}

fn parse_offset(s: &str) -> Option<(i32, i32)> {
    let (a, b) = s.split_once(',')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn client_cursor(hwnd: HWND) -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid out-pointer, our own window.
    unsafe {
        let _ = GetCursorPos(&mut p);
        let _ = ScreenToClient(hwnd, &mut p);
    }
    (p.x, p.y)
}

fn ctrl_down() -> bool {
    // SAFETY: plain key-state query.
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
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
    if start != end {
        i = start as usize;
    } else {
        while i > 0 && text[i - 1] == b' ' as u16 {
            i -= 1;
        }
        while i > 0 && text[i - 1] != b' ' as u16 {
            i -= 1;
        }
    }
    let empty = [0u16];
    // SAFETY: selection then replace with an empty string.
    unsafe {
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(i)), Some(LPARAM(end as isize)));
        SendMessageW(edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(empty.as_ptr() as isize)));
    }
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let orig: WNDPROC = {
        let raw = EDIT_PROC.with(Cell::get);
        // SAFETY: raw is the EDIT class proc returned by SetWindowLongPtrW (a valid WNDPROC) or 0 (None).
        unsafe { std::mem::transmute::<isize, WNDPROC>(raw) }
    };
    match msg {
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_RETURN.0 {
                submit();
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                // Esc cancels listening first; while Foxy works (or waits for an answer) it stops him; otherwise
                // it closes the chat.
                if !cancel_listening() {
                    if with(|p| p.busy).unwrap_or(false) {
                        ui::emit(FaceEvent::StopRequested);
                    } else {
                        hide(true);
                    }
                }
                return LRESULT(0);
            }
            if vk == VK_UP.0 && ctrl_down() {
                with(|p| p.toggle_card());
                return LRESULT(0);
            }
            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                recall(vk == VK_UP.0);
                return LRESULT(0);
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
        // The input has the focus, so the wheel lands here: scroll the conversation instead (a one-line EDIT
        // would swallow it).
        WM_MOUSEWHEEL => {
            // SAFETY: the EDIT's parent is our popup window.
            if let Ok(parent) = unsafe { GetParent(hwnd) } {
                return unsafe { SendMessageW(parent, msg, Some(wp), Some(lp)) };
            }
        }
        // Enter, Esc, Tab, Ctrl+A and Ctrl+Backspace would beep or insert junk in a plain EDIT.
        WM_CHAR if matches!(wp.0, 0x0D | 0x1B | 0x09 | 0x01 | 0x7F) => return LRESULT(0),
        WM_PAINT if CUE_MANUAL.with(Cell::get) => {
            // SAFETY: let the EDIT paint, then draw the cue text over an empty field.
            let r = unsafe { CallWindowProcW(orig, hwnd, msg, wp, lp) };
            // SAFETY: plain query.
            if unsafe { GetWindowTextLengthW(hwnd) } == 0 {
                draw_cue(hwnd);
            }
            return r;
        }
        _ => {}
    }
    // SAFETY: everything else goes to the EDIT itself.
    unsafe { CallWindowProcW(orig, hwnd, msg, wp, lp) }
}

fn draw_cue(edit: HWND) {
    let Some((font, muted)) = with(|p| (p.fonts.as_ref().map(|f| f.ui.0), p.theme.muted)) else { return };
    let Some(font) = font else { return };
    let mut rc = RECT::default();
    // SAFETY: a short-lived DC on our own EDIT, released at the end.
    unsafe {
        let _ = GetClientRect(edit, &mut rc);
        let dc = GetDC(Some(edit));
        SetBkMode(dc, TRANSPARENT);
        text::draw_line(dc, font, t(Msg::ChatCue), rc, muted, DT_LEFT);
        ReleaseDC(Some(edit), dc);
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let (fg, bg, brush) = EDIT_COLORS.with(Cell::get);
            let dc = windows::Win32::Graphics::Gdi::HDC(wp.0 as *mut _);
            // SAFETY: the DC passed by the EDIT for this paint.
            unsafe {
                SetTextColor(dc, win::rgb(fg));
                SetBkColor(dc, win::rgb(bg));
            }
            LRESULT(brush)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: standard paint cycle on our own window.
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            with(|p| {
                p.paint(dc);
                p.chips = CHIPS.with(|c| c.borrow().clone());
            });
            // SAFETY: matches BeginPaint.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => {
            with(|p| {
                let has = edit_text(p.edit).chars().any(|c| !c.is_whitespace());
                if has != p.has_text {
                    p.has_text = has;
                    p.invalidate();
                }
                if !p.cue_native {
                    // SAFETY: repaint the input so the cue text appears/disappears cleanly.
                    unsafe {
                        let _ = InvalidateRect(Some(p.edit), None, true);
                    }
                }
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                // The quick bar closes when the user clicks elsewhere; the full chat stays until closed.
                let keep = with(|p| p.mic != Mic::Off || p.card).unwrap_or(true);
                if !keep {
                    if let Ok(mut at) = auto_hidden_at().lock() {
                        *at = Some(Instant::now());
                    }
                    hide(false);
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if let Some(edit) = with(|p| p.edit) {
                // SAFETY: focus our own child.
                let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit)) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = client_cursor(hwnd);
            with(|p| {
                let h = p.hit(x, y);
                if h != p.hover {
                    p.hover = h;
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = client_cursor(hwnd);
            with(|p| {
                p.pressed = p.hit(x, y);
                p.invalidate();
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = client_cursor(hwnd);
            let clicked = with(|p| {
                let h = p.hit(x, y);
                let pr = p.pressed.take();
                p.invalidate();
                if h == pr { h } else { None }
            })
            .flatten();
            match clicked {
                Some(Hot::Send) => submit(),
                Some(Hot::Mic) => mic_click(),
                Some(Hot::Stop) => ui::emit(FaceEvent::StopRequested),
                Some(Hot::Settings) => ui::emit(FaceEvent::OpenSettings),
                Some(Hot::Close) => hide(true),
                Some(Hot::Suggestion(i)) => {
                    set_input(t(SUGGESTIONS[i]));
                    submit();
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (x, y) = client_cursor(hwnd);
            let over = with(|p| p.hit(x, y).is_some()).unwrap_or(false);
            if over {
                // SAFETY: stock cursor.
                unsafe {
                    if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(c));
                    }
                }
                return LRESULT(1);
            }
            // SAFETY: stock cursor for the rest of the popup (the EDIT sets its own I-beam).
            unsafe {
                if (lp.0 & 0xFFFF) as u32 == 1 {
                    if let Ok(c) = LoadCursorW(None, IDC_ARROW) {
                        SetCursor(Some(c));
                    }
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with(|p| {
                if p.card {
                    p.scroll = (p.scroll + delta * p.px(48.0) / 120).clamp(0, p.scroll_max.get());
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xFFFF) as u32;
            with(|p| {
                if dpi != p.dpi {
                    p.apply_dpi(dpi);
                    p.place(false);
                }
            });
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // SAFETY: default hit test first (outside the client area it knows best).
            let def = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            if def.0 as u32 != HTCLIENT {
                return def;
            }
            let (x, y) = client_cursor(hwnd);
            if with(|p| p.draggable(x, y)).unwrap_or(false) { LRESULT(HTCAPTION as isize) } else { def }
        }
        // A popup has nothing to maximize or a system menu to show.
        WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP => LRESULT(0),
        WM_EXITSIZEMOVE => {
            with(|p| {
                let mut rc = RECT::default();
                // SAFETY: valid out-pointer, our own window.
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(p.hwnd, &mut rc) };
                let mon = Monitor::of_point(rc.left + (rc.right - rc.left) / 2, rc.top + (rc.bottom - rc.top) / 2);
                p.mon = Some(mon);
                save_offset(p.card, (rc.left - mon.work.x, rc.top - mon.work.y));
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            hide(true);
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
    fn offsets_round_trip() {
        assert_eq!(parse_offset("12,-4"), Some((12, -4)));
        assert_eq!(parse_offset(" 3 , 9 "), Some((3, 9)));
        assert_eq!(parse_offset("x,1"), None);
        assert_eq!(parse_offset(""), None);
    }

    #[test]
    fn voice_status_line() {
        let until = t(UNTIL_CLICK);
        assert_eq!(status_text(Mic::Listening, until, Some("old note")).as_deref(), Some(until));
        assert_eq!(status_text(Mic::Transcribing, until, None).as_deref(), Some(t(Msg::Transcribing)));
        assert_eq!(status_text(Mic::Transcribing, until, Some("Getting voice ready: 40%")).as_deref(), Some("Getting voice ready: 40%"));
        assert_eq!(status_text(Mic::Off, until, Some("I didn't hear anything")).as_deref(), Some("I didn't hear anything"));
        assert_eq!(status_text(Mic::Off, until, None), None, "idle: the input gets the whole width");
    }

    #[test]
    fn level_ring_follows_the_voice() {
        assert_eq!(ring_share(0.0), 0.0);
        assert_eq!(ring_share(-1.0), 0.0);
        assert!(ring_share(0.02) > 0.25, "a quiet voice still moves it");
        assert!(ring_share(0.05) < ring_share(0.1));
        assert_eq!(ring_share(0.5), 1.0);
    }

    #[test]
    fn log_prefixes() {
        assert_eq!(classify("you: open mail"), (Kind::User, "open mail".into()));
        assert_eq!(classify("foxy: On it."), (Kind::Foxy, "On it.".into()));
        assert_eq!(classify("✓ Sent"), (Kind::Ok, "Sent".into()));
        assert_eq!(classify("error: no window"), (Kind::Fail, "no window".into()));
        assert_eq!(classify("? Send to 6 people"), (Kind::Ask, "Send to 6 people".into()));
        assert_eq!(classify("· Clicking Send"), (Kind::Step, "Clicking Send".into()));
        assert_eq!(classify("Opening Outlook"), (Kind::Step, "Opening Outlook".into()));
    }
}
