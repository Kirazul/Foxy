//! The chat popup (spec 11.3), styled like Claude's desktop composer with Foxy's identity.
//!
//! - **Bar** (560×56 DIP): the quick composer: Foxy avatar, input, round mic and send buttons. One tap of the
//!   hotkey opens it; it closes after sending (Foxy answers in his own bubble), or when the user goes elsewhere.
//! - **Card** (420×560 DIP): the full chat: header (avatar, "Foxy", status, settings, close), the conversation
//!   log, composer below. A quick second tap of the hotkey (or Ctrl+Up) opens it; it stays open while Foxy works.
//!   With the shared cursor it only lets clicks through while Foxy's own pointer is over it, so the user can
//!   read, select and type (an interjection) while he works, and he can still click whatever is under it.
//!
//! The input is a real multi-line `EDIT` (IME, clipboard, undo): Enter sends, Shift+Enter adds a line, it grows
//! up to five lines and then scrolls; Up in an empty input recalls the last request. The conversation is
//! painted, and its text can be selected like a document: drag, double-click a word, triple-click a message,
//! Ctrl+C / Ctrl+A, a right-click menu, a copy button under each of Foxy's replies, clickable links.
//!
//! The mic button talks instead of typing: click, speak, click again (or just pause) to send; Esc cancels. While
//! listening it turns into an orange stop button with a ring that follows the voice level.
//!
//! Both drag from any empty area and remember where they were put (per mode, relative to the work area).
//! The window is created once and only shown/hidden, so opening is instant. Everything but the input is painted
//! into one DIB per frame; [`crate::guard`] makes sure it is never left on screen unpainted.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DeleteObject, EndPaint,
    GetDC, HBRUSH, InvalidateRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SetBkColor, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_GETSEL, EM_LIMITTEXT, EM_LINEFROMCHAR, EM_LINESCROLL, EM_REPLACESEL,
    EM_SETCUEBANNER, EM_SETMARGINS, EM_SETSEL, WM_MOUSELEAVE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, EC_LEFTMARGIN, EC_RIGHTMARGIN, EN_CHANGE,
    ES_AUTOVSCROLL, ES_MULTILINE, GWLP_WNDPROC, GetClientRect, GetCursorPos, GetSystemMetrics, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, HMENU, HTCAPTION, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM,
    KillTimer, LoadCursorW, PostMessageW, SM_CXDOUBLECLK, SM_CYDOUBLECLK, SW_HIDE, SWP_NOACTIVATE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    WA_INACTIVE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCRBUTTONDOWN, WM_NCRBUTTONUP,
    WM_GETMINMAXINFO, WM_KILLFOCUS, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SETFONT, WM_SIZE, WM_TIMER, WNDPROC,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::PCWSTR;

use foxy_core::i18n::{self, Lang, Msg, t};

use crate::assets::{self, Image};
use crate::chatlog::{self, Kind, Layout, Line, Log, Pos, Sel};
use crate::md::Style;
use crate::gfx::{self, RectF};
use crate::guard;
use crate::text;
use crate::theme::{self, ACCENT, ACCENT_HOVER, ACCENT_PRESSED, DANGER, ON_ACCENT, Theme};
use crate::win::{self, Dib, Font, Monitor};
use crate::{FaceEvent, Mic, ui};

const BAR: (f64, f64) = (560.0, 56.0);
const CARD: (f64, f64) = (420.0, 560.0);
/// The smallest the full chat can be resized to.
const CARD_MIN: (f64, f64) = (360.0, 420.0);
/// The full chat's edges that resize it, inside its frame.
const RESIZE_BORDER: f64 = 6.0;
/// After Foxy's pointer stops over the chat, it stays out of the way this long (his click lands underneath).
/// How long the header's fox shows "done" or "stopped" after a task.
const OUTCOME_FOR: Duration = Duration::from_secs(6);
/// Messages kept across restarts.
const HISTORY_LINES: usize = 200;
/// The card's composer with one line of input.
const CARD_COMPOSER: f64 = 52.0;
/// A second hotkey tap within this long after the first opens the full chat.
const DOUBLE_TAP_MS: u128 = 450;
/// Requests remembered for Up/Down recall.
const MAX_HISTORY: usize = 50;
/// Log entries kept.
const MAX_ENTRIES: usize = 300;
/// The input grows up to this many lines, then scrolls.
const MAX_INPUT_LINES: i32 = 5;
/// How long a voice note ("I didn't hear anything") stays in the composer.
const NOTE_FOR: Duration = Duration::from_secs(4);
/// How long "Copied" shows after the copy button was clicked.
const COPIED_FOR: Duration = Duration::from_millis(1500);
/// What the status line says while listening, by how the take will end.
pub const UNTIL_CLICK: Msg = Msg::UntilClick;
pub const UNTIL_RELEASE: Msg = Msg::UntilRelease;
pub const UNTIL_TAP: Msg = Msg::UntilTap;
const LISTENING: Msg = Msg::Listening;
/// One-click starters shown in the empty full chat.
const SUGGESTIONS: [Msg; 4] = [Msg::Suggest1, Msg::Suggest2, Msg::Suggest3, Msg::Suggest4];

/// Posted to the popup to retry a show or hide that arrived while its state was busy (wParam: what).
const WM_POPUP_RETRY: u32 = WM_APP + 60;
const RETRY_HIDE: usize = 1;
const RETRY_HIDE_RESTORE: usize = 2;
/// Timers on the popup window: follow Foxy's pointer (click-through) and scroll while a selection is dragged
/// past the log's edge.
const TIMER_GHOST: usize = 1;
const TIMER_DRAG: usize = 2;
/// Saves the chat history a moment after it changed.
const TIMER_SAVE: usize = 3;
const GHOST_MS: u32 = 30;
const DRAG_MS: u32 = 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hot {
    Send,
    Mic,
    Stop,
    Settings,
    Close,
    Suggestion(usize),
    /// The copy button under Foxy's reply `id`.
    Copy(u64),
    /// "↓ New messages".
    NewPill,
    /// Header: start a new conversation.
    NewChat,
    /// Header: how Foxy works (opens the mode menu).
    Mode,
    /// Under your last message: send it again, or put it back in the input to change it.
    Retry(u64),
    Edit(u64),
    /// The control strip's button while a task is paused, taken over or stopped: "Resume" / "Give back".
    Resume,
    /// A queued request's row in the control strip, its "Do now" and its ✕.
    Queued(usize),
    DoNow(usize),
    Unqueue(usize),
}

/// What Foxy is doing, as the header's fox shows it at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Listening,
    Transcribing,
    Thinking,
    Acting,
    Waiting,
    Paused,
    Done,
    Error,
}

impl Activity {
    /// The pose his head takes.
    fn pose(self) -> foxy_core::Pose {
        use foxy_core::Pose;
        match self {
            Activity::Idle => Pose::Peek,
            Activity::Listening => Pose::Curious,
            Activity::Transcribing | Activity::Thinking => Pose::Think,
            Activity::Acting => Pose::Type,
            Activity::Waiting => Pose::Ask,
            Activity::Paused => Pose::Shh,
            Activity::Done => Pose::Happy,
            Activity::Error => Pose::Puzzled,
        }
    }

    /// What the tooltip on his head says.
    fn tip(self) -> Msg {
        match self {
            Activity::Idle => Msg::StateIdle,
            Activity::Listening => Msg::Listening,
            Activity::Transcribing => Msg::Transcribing,
            Activity::Thinking => Msg::StateThinking,
            Activity::Acting => Msg::StateActing,
            Activity::Waiting => Msg::StateWaiting,
            Activity::Paused => Msg::StatePaused,
            Activity::Done => Msg::StateDone,
            Activity::Error => Msg::StateError,
        }
    }

    /// It moves (the header needs frames).
    fn animated(self) -> bool {
        !matches!(self, Activity::Idle | Activity::Paused)
    }
}

/// Pure: what Foxy is doing. `thinking`: his last pose was "think" (he waits on the model); `outcome`: how the
/// last task ended, while that is recent.
fn activity(mic: Mic, busy: bool, waiting: bool, paused: bool, thinking: bool, outcome: Option<bool>) -> Activity {
    match () {
        _ if mic == Mic::Listening => Activity::Listening,
        _ if mic == Mic::Transcribing => Activity::Transcribing,
        _ if waiting => Activity::Waiting,
        _ if busy && paused => Activity::Paused,
        _ if outcome == Some(true) => Activity::Done,
        _ if outcome == Some(false) => Activity::Error,
        _ if busy && thinking => Activity::Thinking,
        _ if busy => Activity::Acting,
        _ => Activity::Idle,
    }
}

/// Pure: the header's status line, only when it says something ("Listening…", "Step 3 · Opening Paint").
/// `live`: the task's own phase line when it says more than "Thinking" ("Looking at the screen…", "Clicking
/// \"Save\"", "Trying again in 3 s…").
fn header_status(a: Activity, until: &str, steps: u32, step: &str, live: Option<&str>) -> Option<String> {
    match a {
        Activity::Listening => Some(until.to_string()),
        Activity::Transcribing => Some(t(Msg::Transcribing).to_string()),
        Activity::Waiting => Some(t(Msg::StateWaiting).to_string()),
        Activity::Paused => Some(t(Msg::StatePaused).to_string()),
        Activity::Thinking | Activity::Acting if live.is_some_and(|l| !l.trim().is_empty()) => live.map(str::to_string),
        Activity::Thinking | Activity::Acting if steps > 0 && !step.is_empty() => {
            Some(i18n::tf(Msg::StepStatus, &[("n", &steps), ("text", &step)]))
        }
        Activity::Thinking | Activity::Acting => Some(t(Msg::StateThinking).to_string()),
        Activity::Idle | Activity::Done | Activity::Error => None,
    }
}

/// The header's status line as painted, and the change in progress.
#[derive(Default)]
struct StatusLine {
    now: Option<String>,
    prev: Option<String>,
    kind: &'static str,
    changed: Option<Instant>,
    slide: bool,
}

impl StatusLine {
    /// Show `line` (of a phase of `kind`); a change starts the transition.
    fn set(&mut self, line: Option<String>, kind: &'static str) {
        if line == self.now {
            return;
        }
        // The model's thoughts follow each other: they crossfade in place; anything else slides.
        self.slide = !(kind == "reasoning" && self.kind == "reasoning" && self.now.is_some() && line.is_some());
        self.prev = std::mem::replace(&mut self.now, line);
        self.kind = kind;
        self.changed = Some(Instant::now());
    }
}

trait Since {
    fn elapsed(&self) -> Duration;
}

impl Since for Option<Instant> {
    /// Long ago when never.
    fn elapsed(&self) -> Duration {
        self.map_or(Duration::from_secs(3600), |t| t.elapsed())
    }
}

/// Model phases: sent and waiting, thinking, writing the next step.
fn model_phase(kind: &str) -> bool {
    matches!(kind, "thinking" | "reasoning" | "writing")
}

/// Pure: the elapsed time next to a model phase that has lasted `secs`, from 3 s on ("· 7 s").
fn elapsed_note(kind: &str, secs: u64) -> Option<String> {
    (model_phase(kind) && secs >= 3).then(|| format!("· {}", i18n::tf(Msg::ElapsedSecs, &[("n", &secs)])))
}

/// Pure: past 15 s of waiting on the service or of writing, the line says so gently ("Still working on it…"); the
/// model's own thoughts are always shown as they are, and only the watchdog ever says "stalled".
fn gentle_line(kind: &str, secs: u64, line: String) -> String {
    if matches!(kind, "thinking" | "writing") && secs >= 15 { t(Msg::StatusStillWorking).to_string() } else { line }
}

/// Pure: what the task's phase says about the state fox: (thinking, waiting for you, the line to show). None
/// when there is no phase yet (the pose decides then).
fn phase(status: Option<&foxy_core::TaskStatus>) -> Option<(bool, bool, Option<String>)> {
    use foxy_core::{TaskStatus as S, UserWait};
    Some(match status? {
        // The model's own phase is shown as it is: asking, its latest line of reasoning, or writing.
        S::Thinking { .. } | S::Reasoning { .. } | S::Writing { .. } => (true, false, Some(status?.line())),
        S::Looking | S::Retrying { .. } | S::Stalled { .. } => (true, false, Some(status?.line())),
        S::Acting { .. } | S::WaitingForApp { .. } => (false, false, Some(status?.line())),
        S::WaitingForYou { why: UserWait::Talking } => (false, false, None),
        // Paused or taken over: the line says how to go on.
        S::WaitingForYou { why: UserWait::Paused | UserWait::TookOver } => (false, false, Some(status?.line())),
        S::WaitingForYou { .. } => (false, true, None),
        S::Finished { .. } => return None,
    })
}

/// Pure: the window rect `w` covers part of the target `t`.
fn covers(w: RECT, t: foxy_core::Rect) -> bool {
    w.left < t.x + t.w && t.x < w.right && w.top < t.y + t.h && t.y < w.bottom
}

/// Pure: should the chat step aside for Foxy's pointer? Only while he works and his pointer is actually over it
/// (where it is drawn now, never where it is headed: the destination alone is no reason to hide).
fn steps_aside(busy: bool, visible: bool, over: bool) -> bool {
    busy && visible && over
}

/// Pure: the full chat's size in pixels for a saved size in DIP (or the default), at `dpi`, never smaller than
/// [`CARD_MIN`] nor larger than the work area.
fn card_size(saved: Option<(i32, i32)>, dpi: u32, work: (i32, i32)) -> (i32, i32) {
    let (w, h) = saved.map_or((CARD.0, CARD.1), |(w, h)| (f64::from(w), f64::from(h)));
    let fit = |dip: f64, min: f64, max: i32| win::scale(dip.max(min), dpi).min(max).max(win::scale(min, dpi).min(max));
    (fit(w, CARD_MIN.0, work.0), fit(h, CARD_MIN.1, work.1))
}

/// Pure: which resize edge a client point is on (a `HT*` code), or None. `b`: the border's width in pixels.
fn resize_edge(x: i32, y: i32, w: i32, h: i32, b: i32) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
};
    let corner = b * 2;
    let (l, r, t, btm) = (x < b, x >= w - b, y < b, y >= h - b);
    let (lc, rc, tc, bc) = (x < corner, x >= w - corner, y < corner, y >= h - corner);
    Some(match () {
        _ if (t && lc) || (l && tc) => HTTOPLEFT,
        _ if (t && rc) || (r && tc) => HTTOPRIGHT,
        _ if (btm && lc) || (l && bc) => HTBOTTOMLEFT,
        _ if (btm && rc) || (r && bc) => HTBOTTOMRIGHT,
        _ if l => HTLEFT,
        _ if r => HTRIGHT,
        _ if t => HTTOP,
        _ if btm => HTBOTTOM,
        _ => return None,
    })
}

// --- The control strip: Resume / Give back and the queue, docked under the full chat's header -----------------

/// What the strip's state row says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StripState {
    /// "Wait": an amber dot, "Paused", the task, and Resume.
    Paused,
    /// The user clicked while Foxy worked: a hand, "You took over", and Give back.
    TookOver,
    /// Stopped a moment ago and still resumable: "Stopped", the task, and an outlined Resume.
    Stopped,
}

/// Pure: the strip's state row for an interruption state (None: no row).
fn strip_state(c: &foxy_core::ControlView) -> Option<StripState> {
    use foxy_core::ControlPhase as P;
    match c.phase {
        P::Paused => Some(StripState::Paused),
        P::TookOver => Some(StripState::TookOver),
        P::Idle if c.resumable.is_some() => Some(StripState::Stopped),
        _ => None,
    }
}

/// Pure: the strip has something to show.
fn strip_shows(c: &foxy_core::ControlView) -> bool {
    strip_state(c).is_some() || !c.queue.is_empty()
}

/// Pure: the task a state row is about, on one line (a resumed task's own note after its request is left out).
fn strip_goal(c: &foxy_core::ControlView, s: StripState) -> Option<String> {
    let g = if s == StripState::Stopped { c.resumable.as_deref() } else { c.goal.as_deref() }?;
    let line = g.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.to_string())
}

/// The strip lists this many queued requests, then "+N more".
const STRIP_ROWS: usize = 3;
/// How long the strip takes to open or close, in ms.
const STRIP_MS: f64 = 180.0;
/// A button's tooltip shows after the pointer rests on it this long.
const TIP_DELAY: Duration = Duration::from_millis(450);

/// The strip's sizes in pixels at one DPI, with the widths of its measured buttons.
#[derive(Clone, Copy, Debug)]
struct StripMetrics {
    /// The content column's inset from the card's edges (the log's own inset).
    pad_x: i32,
    /// Above the first line and below the last.
    pad_y: i32,
    state_h: i32,
    button_h: i32,
    /// Resume / Give back: padding, glyph, gap, label.
    button_w: i32,
    /// Between the state row and "Up next".
    gap: i32,
    caption_h: i32,
    row_h: i32,
    /// A row's hover highlight reaches this far past the content column; also the badge-to-text gap.
    row_pad: i32,
    badge: i32,
    action_h: i32,
    action_gap: i32,
    do_now_w: i32,
    more_h: i32,
}

impl StripMetrics {
    /// `button_label_w`: the state button's label, `do_now_label_w`: "Do now", both measured in pixels.
    fn new(dpi: u32, button_label_w: i32, do_now_label_w: i32) -> StripMetrics {
        let p = |d: f64| win::scale(d, dpi);
        StripMetrics {
            pad_x: p(16.0),
            pad_y: p(8.0),
            state_h: p(36.0),
            button_h: p(28.0),
            button_w: p(12.0) + p(12.0) + p(6.0) + button_label_w + p(14.0),
            gap: p(4.0),
            caption_h: p(24.0),
            row_h: p(32.0),
            row_pad: p(8.0),
            badge: p(18.0),
            action_h: p(24.0),
            action_gap: p(2.0),
            do_now_w: do_now_label_w + p(20.0),
            more_h: p(24.0),
        }
    }
}

/// The state row: its indicator (dot or glyph), its words, its button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StripStateRow {
    kind: StripState,
    icon: RECT,
    text: RECT,
    button: RECT,
}

/// One queued request: the whole row (its hover highlight), its number, its words (shorter while the row is
/// hovered and its buttons show), "Do now" and ✕.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StripRow {
    row: RECT,
    badge: RECT,
    text: RECT,
    text_hover: RECT,
    do_now: RECT,
    remove: RECT,
}

/// The control strip laid out in client pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct StripLayout {
    /// The whole strip; its last pixel row is the hairline divider, and the log starts at its bottom.
    area: RECT,
    state: Option<StripStateRow>,
    /// "Up next".
    caption: Option<RECT>,
    rows: Vec<StripRow>,
    /// "+N more" and N.
    more: Option<(RECT, usize)>,
}

/// Pure: the control strip across the card from `left` to `right`, starting at `top`: the state row (indicator,
/// words, its button at the right), then "Up next" with at most [`STRIP_ROWS`] queued requests and "+N more",
/// then the hairline divider. Zero height when there is nothing to show.
fn strip_layout(left: i32, top: i32, right: i32, state: Option<StripState>, queued: usize, m: &StripMetrics) -> StripLayout {
    let mut l = StripLayout { area: RECT { left, top, right, bottom: top }, ..Default::default() };
    if state.is_none() && queued == 0 {
        return l;
    }
    let (x0, x1) = (left + m.pad_x, right - m.pad_x);
    let mut y = top + m.pad_y;
    if let Some(kind) = state {
        let cy = y + m.state_h / 2;
        let bt = cy - m.button_h / 2;
        let button = RECT { left: (x1 - m.button_w).max(x0), top: bt, right: x1, bottom: bt + m.button_h };
        let it = cy - m.badge / 2;
        let icon = RECT { left: x0, top: it, right: x0 + m.badge, bottom: it + m.badge };
        let tx = icon.right + m.row_pad;
        let text = RECT { left: tx, top: y, right: (button.left - m.row_pad).max(tx), bottom: y + m.state_h };
        l.state = Some(StripStateRow { kind, icon, text, button });
        y += m.state_h;
        if queued > 0 {
            y += m.gap;
        }
    }
    if queued > 0 {
        l.caption = Some(RECT { left: x0, top: y, right: x1, bottom: y + m.caption_h });
        y += m.caption_h;
        let tx = x0 + m.badge + m.row_pad;
        for _ in 0..queued.min(STRIP_ROWS) {
            let cy = y + m.row_h / 2;
            let bt = cy - m.badge / 2;
            let at = cy - m.action_h / 2;
            let remove = RECT { left: x1 - m.action_h, top: at, right: x1, bottom: at + m.action_h };
            let dr = remove.left - m.action_gap;
            let do_now = RECT { left: dr - m.do_now_w, top: at, right: dr, bottom: at + m.action_h };
            let text = RECT { left: tx, top: y, right: x1, bottom: y + m.row_h };
            l.rows.push(StripRow {
                row: RECT { left: x0 - m.row_pad, top: y, right: x1 + m.row_pad, bottom: y + m.row_h },
                badge: RECT { left: x0, top: bt, right: x0 + m.badge, bottom: bt + m.badge },
                text,
                text_hover: RECT { right: (do_now.left - m.row_pad).max(tx), ..text },
                do_now,
                remove,
            });
            y += m.row_h;
        }
        if queued > STRIP_ROWS {
            l.more = Some((RECT { left: tx, top: y, right: x1, bottom: y + m.more_h }, queued - STRIP_ROWS));
            y += m.more_h;
        }
    }
    l.area.bottom = y + m.pad_y + 1;
    l
}

impl StripLayout {
    /// The same layout moved down by `dy` pixels.
    fn shifted(&self, dy: i32) -> StripLayout {
        let mv = |r: RECT| RECT { top: r.top + dy, bottom: r.bottom + dy, ..r };
        StripLayout {
            area: mv(self.area),
            state: self.state.map(|s| StripStateRow { icon: mv(s.icon), text: mv(s.text), button: mv(s.button), ..s }),
            caption: self.caption.map(mv),
            rows: self
                .rows
                .iter()
                .map(|r| StripRow {
                    row: mv(r.row),
                    badge: mv(r.badge),
                    text: mv(r.text),
                    text_hover: mv(r.text_hover),
                    do_now: mv(r.do_now),
                    remove: mv(r.remove),
                })
                .collect(),
            more: self.more.map(|(r, n)| (mv(r), n)),
        }
    }

    /// Pure: what a click at (x, y) hits: the state button, a queued row's ✕ or "Do now", or the row itself.
    fn hit(&self, x: i32, y: i32) -> Option<Hot> {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if self.state.is_some_and(|s| inside(s.button)) {
            return Some(Hot::Resume);
        }
        let (i, r) = self.rows.iter().enumerate().find(|(_, r)| inside(r.row))?;
        Some(if inside(r.remove) {
            Hot::Unqueue(i)
        } else if inside(r.do_now) {
            Hot::DoNow(i)
        } else {
            Hot::Queued(i)
        })
    }
}

/// Pure: the strip's buttons in keyboard order: the state row's, then each queued row's "Do now" and ✕.
fn strip_targets(l: &StripLayout) -> Vec<Hot> {
    let state = l.state.map(|_| Hot::Resume);
    state.into_iter().chain((0..l.rows.len()).flat_map(|i| [Hot::DoNow(i), Hot::Unqueue(i)])).collect()
}

/// Pure: where Tab (or Shift+Tab, `back`) moves the keyboard from `at` among the strip's `targets`: in from the
/// input at the first (or last), then along; past either end, back to the input (None).
fn strip_step(targets: &[Hot], at: Option<Hot>, back: bool) -> Option<Hot> {
    let i = match at.and_then(|h| targets.iter().position(|t| *t == h)) {
        None => return if back { targets.last().copied() } else { targets.first().copied() },
        Some(i) => i,
    };
    let j = if back { i.checked_sub(1)? } else { i + 1 };
    targets.get(j).copied()
}

/// Pure: the strip's height `k` (0..=1, eased) of the way from `from` to `to` pixels.
fn strip_height(from: i32, to: i32, k: f64) -> i32 {
    from + ((to - from) as f64 * k.clamp(0.0, 1.0)).round() as i32
}

/// What a drag in the log selects by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Chars,
    /// Whole words, from the word first double-clicked.
    Words(Pos, Pos),
    /// Whole messages, from the message first triple-clicked.
    Messages(u64),
}

struct Fonts {
    ui: Font,
    semi: Font,
    label: Font,
    /// Button labels (Resume, Give back).
    label_semi: Font,
    /// The queue's number badges.
    small: Font,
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
    new_chat: Option<RECT>,
    mode: Option<RECT>,
    /// The header's state fox: centre and radius.
    icon: (i32, i32, i32),
    /// The header's status line.
    head_status: Option<RECT>,
    /// The control strip as shown now (under the header, above the log; shorter while it opens or closes).
    strip: Option<RECT>,
}

/// The log laid out for one width, DPI and set of messages.
struct Cached {
    key: (i32, u32, u64),
    layout: Layout,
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
    log: Log,
    /// Bumped on every change to the messages (the layout cache's key).
    log_ver: u64,
    cache: Option<Cached>,
    /// Pixels scrolled up from the newest line.
    scroll: i32,
    /// The furthest the log can scroll up, as of the last layout (so the wheel never scrolls into empty space).
    scroll_max: Cell<i32>,
    /// Messages arrived while the user was scrolled up (shows "↓ New messages").
    unseen: bool,
    avatar: Option<(i32, Image)>,
    rects: Rects,
    hover: Option<Hot>,
    pressed: Option<Hot>,
    /// The control strip's button the keyboard is on (Tab from an empty input), drawn with a focus ring.
    strip_focus: Option<Hot>,
    /// The Space that pressed a strip button: its character must not land in the input.
    swallow_space: bool,
    pulse_since: Instant,
    /// Sent requests, oldest first, and the recall position while browsing them with Up/Down.
    history: Vec<String>,
    recall: Option<usize>,
    /// When the hotkey was last tapped (double-tap detection).
    last_tap: Option<Instant>,
    /// Clicks pass through the chat (Foxy's pointer is over it while he works).
    click_through: bool,
    /// The empty-state mascot and the suggestion chips (client rects), laid out when painted.
    hero: Option<(i32, Image)>,
    /// Foxy's avatar beside his replies.
    chat_avatar: Option<Image>,
    chips: Vec<RECT>,
    /// The selected conversation text.
    sel: Option<Sel>,
    drag: Option<Drag>,
    /// The last click in the log: when, where, and how many in a row (double / triple click).
    clicks: (Option<Instant>, i32, i32, u32),
    /// A link pressed in the log: opened on release unless the press became a selection.
    pending_link: Option<String>,
    /// The last click was in the conversation: Ctrl+A and Ctrl+C act on it rather than on the input.
    log_focus: bool,
    /// The message under the mouse (its copy button shows), and the reply just copied.
    hover_item: Option<u64>,
    copied: Option<(u64, Instant)>,
    /// Lines the input shows (1..=MAX_INPUT_LINES).
    input_lines: i32,
    /// Since it opened, the chat had the foreground at some point; and what had it when the chat opened.
    was_active: bool,
    fg_at_open: HWND,
    tracking_leave: bool,
    /// Foxy's last pose (the header tells thinking from acting by it).
    pose: foxy_core::Pose,
    /// The running task waits for the user.
    paused: bool,
    /// The running task's newest phase (Thinking, Looking, Acting, …), cleared when it ends.
    task_status: Option<foxy_core::TaskStatus>,
    /// What Foxy is about to act on (screen pixels), while a task runs: the chat never covers it.
    target: Option<foxy_core::Rect>,
    /// The kind of the task's phase and when it began (the elapsed time of a long model call).
    phase_since: (&'static str, Instant),
    /// The header's status line as painted, the one before it, when it changed and whether it slides (a new kind
    /// of phase) or only fades (the model's next line of thought).
    line: StatusLine,
    /// When the newest status arrived, until it is painted (the status latency measure).
    status_at: Option<Instant>,
    /// The interruption state: phase, queue, resumable task (see [`set_control`]).
    control: foxy_core::ControlView,
    /// What the control strip shows: the interruption state, or while the strip closes, the last one it showed.
    strip_view: foxy_core::ControlView,
    /// The strip's height when it last began to change, and when (None: settled).
    strip_anim: Option<(i32, Instant)>,
    /// The strip laid out (client pixels) at its full height and placed where it shows now.
    strip: StripLayout,
    /// When the pointer came onto what it is over, and whether that button's tooltip shows.
    hover_at: Instant,
    tip_up: bool,
    /// How the last task ended, and when.
    outcome: Option<(bool, Instant)>,
    /// Steps of the running task, and the latest one's words.
    steps: u32,
    step_text: String,
    /// The activity shown and since when (its animations start there).
    shown: (Activity, Instant),
    mode: crate::Mode,
    /// The mouse is over the header's fox (its tooltip shows).
    hover_icon: bool,
    /// Heads in each pose, at the size last asked for.
    heads: Vec<(foxy_core::Pose, i32, Image)>,
    /// Monospace for code.
    mono: Option<Font>,
    /// The Settings page covers the chat.
    page_settings: bool,
}

thread_local! {
    static STATE: RefCell<Option<Popup>> = const { RefCell::new(None) };
    /// Edit colours, readable while the state is borrowed (WM_CTLCOLOREDIT arrives synchronously).
    static EDIT_COLORS: Cell<(u32, u32, isize)> = const { Cell::new((0xFAF9F5, 0x30302E, 0)) };
    static EDIT_PROC: Cell<isize> = const { Cell::new(0) };
    static CUE_MANUAL: Cell<bool> = const { Cell::new(false) };
    /// While Foxy works, the empty input says what he is doing in full (the header has room for a few words).
    static LIVE_CUE: RefCell<String> = const { RefCell::new(String::new()) };
    /// The cue's font and colour, readable while the state is borrowed (the EDIT paints at any time).
    static CUE_STYLE: Cell<(isize, u32)> = const { Cell::new((0, 0x8F8D86)) };
    /// Suggestion chip rects from the last paint (painting borrows the popup immutably).
    static CHIPS: RefCell<Vec<RECT>> = const { RefCell::new(Vec::new()) };
    /// The popup and its input, reachable without borrowing the state.
    static HWNDS: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

/// The live microphone level (f32 bits), set from the app's thread.
static LEVEL: AtomicU32 = AtomicU32::new(0);
/// The chat is on screen (see [`chat_open`]).
static OPEN: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Popup) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub(crate) fn hwnds() -> (HWND, HWND) {
    let (a, b) = HWNDS.with(Cell::get);
    (HWND(a as *mut _), HWND(b as *mut _))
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
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32),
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
    HWNDS.with(|h| h.set((hwnd.0 as isize, edit.0 as isize)));
    // SAFETY: replacing the EDIT's window proc with ours; the original is kept and called for everything else.
    let orig = unsafe { SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as isize) };
    EDIT_PROC.with(|p| p.set(orig));
    let cue = win::wide(t(Msg::ChatCue));
    // SAFETY: no length limit beyond the control's own (long pastes fit); EM_SETCUEBANNER copies the string (it
    // only works on single-line EDITs, so a multi-line one draws the cue itself).
    let cue_native = unsafe {
        SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(0)), Some(LPARAM(0)));
        SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize))).0 != 0
    };
    CUE_MANUAL.with(|c| c.set(!cue_native));
    win::exclude_from_capture(hwnd);
    win::dwm_round(hwnd, false);
    win::dwm_backdrop(hwnd, 3);
    // While it steps aside for Foxy's pointer it is open but meant to be off screen.
    guard::register(hwnd, "chat", guard::Kind::Painted, || with(|p| p.visible && !p.click_through), || hide(false));
    STATE.with(|s| {
        *s.borrow_mut() = Some(Popup::new(hwnd, edit));
    });
    load_history();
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
        // SAFETY: EM_SETCUEBANNER copies the string (a multi-line input draws the cue itself, see `draw_cue`).
        unsafe {
            SendMessageW(p.edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
            let _ = InvalidateRect(Some(p.edit), None, true);
        }
        if p.dpi != 0 {
            p.apply_dpi(p.dpi);
        }
        p.cache = None;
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

/// Settings over the conversation (`on`), or back to the conversation. Opening it opens the full chat.
pub fn show_page(on: bool) {
    if on {
        show_card();
    }
    let focus = with(|p| {
        if p.page_settings == on {
            return None;
        }
        p.page_settings = on;
        p.hover = None;
        p.pressed = None;
        p.hover_item = None;
        p.end_drag();
        // SAFETY: the input hides under the page and comes back with the conversation.
        unsafe {
            let _ = ShowWindow(p.edit, if on { SW_HIDE } else { windows::Win32::UI::WindowsAndMessaging::SW_SHOWNA });
        }
        p.layout();
        p.invalidate();
        (!on && p.visible).then_some(p.edit)
    })
    .flatten();
    if let Some(edit) = focus {
        // SAFETY: focus our own child.
        let _ = unsafe { SetFocus(Some(edit)) };
    }
}

/// The chat window's client size, in pixels.
pub fn client_size() -> (i32, i32) {
    let (popup, _) = hwnds();
    let mut rc = RECT::default();
    // SAFETY: valid out-pointer, our own window.
    let _ = unsafe { GetClientRect(popup, &mut rc) };
    (rc.right - rc.left, rc.bottom - rc.top)
}

/// The chat window's DPI (0 before it first opens).
pub fn dpi() -> u32 {
    with(|p| p.dpi).unwrap_or(0)
}

/// The Settings page is on screen: the chat is open, not stepped aside, and shows the page.
pub fn page_on_screen() -> Option<bool> {
    with(|p| p.visible && !p.click_through && p.page_settings)
}

/// The hotkey was tapped: closed → quick bar; a second tap soon after → full chat; open but somewhere the user
/// isn't typing (another window has the keyboard) → back to the front; otherwise close.
pub fn on_tap() {
    let (visible, card, recent) = with(|p| {
        let recent = p.last_tap.is_some_and(|t| t.elapsed().as_millis() <= DOUBLE_TAP_MS);
        p.last_tap = Some(Instant::now());
        (p.visible, p.card, recent)
    })
    .unwrap_or((false, false, false));
    let focused = is_ours(win::foreground());
    match (visible, card, recent) {
        (false, _, _) => show(false),
        (true, false, true) => show_card(),
        (true, card, false) if !focused => open(false, card),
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
            p.fg_at_open = fg;
            p.was_active = false;
            let mon = Monitor::at_cursor();
            p.mon = Some(mon);
            p.apply_theme(theme::current());
            p.apply_dpi(mon.dpi);
            p.card = card;
            p.scroll = 0;
            p.unseen = false;
            p.visible = true;
            OPEN.store(true, Ordering::Relaxed);
            p.place(true);
        } else if card && !p.card {
            p.toggle_card();
        } else {
            p.layout();
            p.invalidate();
        }
        p.update_click_through();
        p.sync_timers();
        (p.hwnd, p.edit)
    });
    let Some((hwnd, edit)) = focus else {
        // The state is busy (a nested message loop): try again as soon as it is free.
        let (popup, _) = hwnds();
        // SAFETY: posting to our own window.
        let _ = unsafe { PostMessageW(Some(popup), WM_POPUP_RETRY, WPARAM(if card { 4 } else { 3 }), LPARAM(listening as isize)) };
        return;
    };
    win::force_foreground(hwnd, Some(edit));
    // SAFETY: caret to the end of the input.
    unsafe {
        let n = GetWindowTextLengthW(edit).max(0) as usize;
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
    }
    if win::foreground() == hwnd {
        with(|p| p.was_active = true);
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
        p.hover_item = None;
        p.end_drag();
        p.update_click_through();
        p.sync_timers();
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(p.hwnd, SW_HIDE);
        }
        Some(p.prev_fg)
    });
    if prev.is_some() {
        // Closing the chat on the Settings page drops its changes, as Cancel does.
        crate::settings::cancel_page();
    }
    match prev {
        // The state is busy: hide as soon as it is free (never leave the chat up because of a re-entrant call).
        None => {
            let (popup, _) = hwnds();
            let what = if restore { RETRY_HIDE_RESTORE } else { RETRY_HIDE };
            // SAFETY: posting to our own window.
            let _ = unsafe { PostMessageW(Some(popup), WM_POPUP_RETRY, WPARAM(what), LPARAM(0)) };
        }
        Some(Some(prev)) if restore => win::restore_foreground(prev),
        Some(_) => {}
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

/// The quick bar closes because the user went elsewhere.
fn auto_hide() {
    if let Ok(mut at) = auto_hidden_at().lock() {
        *at = Some(Instant::now());
    }
    hide(false);
}

/// Pure: should the quick bar close now? It stays while it (or another Foxy window) has the foreground, as the
/// full chat, and while the mic is on. Otherwise it closes once it lost the foreground, or, if it never got it,
/// once the user moved on from the window that was in front when it opened.
fn bar_should_close(card: bool, mic: Mic, fg_is_ours: bool, was_active: bool, fg_moved_on: bool) -> bool {
    !card && mic == Mic::Off && !fg_is_ours && (was_active || fg_moved_on)
}

/// Every few hundred milliseconds (the UI thread's watchdog timer): close the quick bar if the user went
/// elsewhere and its deactivation was missed (it never had the keyboard, or the mic kept it open meanwhile).
pub fn watch() {
    let close = with(|p| {
        if !p.visible {
            return false;
        }
        let fg = win::foreground();
        let ours = is_ours(fg);
        if ours {
            p.was_active = true;
        }
        bar_should_close(p.card, p.mic, ours, p.was_active, fg != p.fg_at_open)
    })
    .unwrap_or(false);
    if close {
        auto_hide();
    }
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

/// What Esc does, in order: drop a running take; clear a selection in the conversation the user is working
/// with; while Foxy works in the full chat (whose header says "Esc to stop"), stop him, as a real Esc does
/// anywhere; otherwise close. The quick bar never stops a task: it just closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscAction {
    CancelTake,
    ClearSelection,
    Stop,
    Close,
}

fn esc_action(listening: bool, selecting: bool, card: bool, busy: bool) -> EscAction {
    match () {
        _ if listening => EscAction::CancelTake,
        _ if selecting => EscAction::ClearSelection,
        _ if card && busy => EscAction::Stop,
        _ => EscAction::Close,
    }
}

fn escape() {
    let action = with(|p| esc_action(p.mic == Mic::Listening, p.log_focus && p.sel.is_some(), p.card, p.busy));
    match action {
        Some(EscAction::CancelTake) => {
            cancel_listening();
        }
        Some(EscAction::ClearSelection) => {
            with(|p| {
                p.sel = None;
                p.log_focus = false;
                p.invalidate();
            });
        }
        Some(EscAction::Stop) => ui::emit(FaceEvent::StopRequested),
        Some(EscAction::Close) => hide(true),
        None => {}
    }
    ui::emit(FaceEvent::StopSpeaking);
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
    let (_, edit) = hwnds();
    let w = win::wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    // SAFETY: our own EDIT; w is null-terminated.
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
    }
    show(false);
}

/// Append a line to the conversation log. The newest message shows, unless the user scrolled up to read: then
/// the view stays put and "↓ New messages" appears.
pub fn log(line: &str) {
    with(|p| {
        if !p.log.push(line, MAX_ENTRIES) {
            return;
        }
        let (kind, text) = chatlog::classify(line);
        match kind {
            Kind::Step if p.busy && p.outcome.is_none() => {
                p.steps += 1;
                p.step_text = text.lines().next().unwrap_or_default().chars().take(80).collect();
            }
            Kind::Ok | Kind::Fail if p.busy => p.outcome = Some((kind == Kind::Ok, Instant::now())),
            _ => {}
        }
        p.log_ver += 1;
        p.schedule_save();
        if p.scroll > 0 {
            p.unseen = true;
        }
        p.sel = p.sel.and_then(|s| p.log.clamp(s));
        if p.visible && p.card {
            p.invalidate();
        }
    });
}

/// Foxy is about to act on `r`: if the chat covers it, it steps aside until he works elsewhere or the task ends.
pub fn set_target(r: foxy_core::Rect) {
    with(|p| {
        p.target = (r.w > 0 && r.h > 0).then_some(r);
        p.update_click_through();
    });
}

pub fn set_busy(on: bool) {
    with(|p| {
        if !on {
            p.target = None;
        }
        if on && !p.busy {
            p.steps = 0;
            p.step_text.clear();
            p.outcome = None;
            p.paused = false;
        }
        if !on {
            p.task_status = None;
        }
        p.busy = on;
        p.update_click_through();
        p.sync_timers();
        if p.visible {
            p.layout();
            p.invalidate();
        }
    });
}

/// Foxy's pose changed (the header's fox tells thinking from acting).
pub fn set_pose(pose: foxy_core::Pose) {
    with(|p| {
        if p.pose != pose {
            p.pose = pose;
            p.relayout();
        }
    });
}

/// The running task waits for the user, or goes on.
/// The running task's phase changed: the state fox and its line follow it.
pub fn set_task_status(status: foxy_core::TaskStatus) {
    with(|p| {
        let now = Instant::now();
        if status.kind() != p.phase_since.0 {
            p.phase_since = (status.kind(), now);
        }
        p.status_at = Some(now);
        p.task_status = (!matches!(status, foxy_core::TaskStatus::Finished { .. })).then_some(status);
        if p.visible {
            p.invalidate_icon();
        }
    });
    ui::wake();
}

/// Where an interruptible task stands (the full chat's control strip: Resume / Give back, the queue). The strip
/// opens and closes smoothly while the full chat shows; when it closes it keeps showing what it said until it is
/// gone.
pub fn set_control(view: foxy_core::ControlView) {
    with(|p| {
        if p.control != view {
            let animate = p.visible && p.card;
            let shown = p.rects.strip.map_or(0, |r| r.bottom - r.top);
            if strip_shows(&view) || !animate {
                p.strip_view = view.clone();
            }
            p.control = view;
            p.strip_anim = animate.then(|| (shown, Instant::now()));
            p.relayout();
        }
    });
    ui::wake();
}

pub fn set_paused(on: bool) {
    with(|p| {
        p.paused = on;
        p.relayout();
    });
    ui::wake();
}

/// How Foxy works (the header's switch).
pub fn set_mode(m: crate::Mode) {
    with(|p| {
        p.mode = m;
        p.relayout();
    });
}

/// Animate the mic button (pulse, level ring, spinner), let a voice note and "Copied" expire. Returns true while
/// it needs frames.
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
        if p.copied.is_some_and(|(_, t)| t.elapsed() >= COPIED_FOR) {
            p.copied = None;
            p.invalidate();
        }
        // The header's fox: a new state restarts its animation; animated states need frames.
        let a = p.activity();
        if a != p.shown.0 {
            p.shown = (a, Instant::now());
            p.layout();
            p.invalidate();
        }
        if p.outcome.is_some_and(|(_, at)| at.elapsed() >= OUTCOME_FOR) && !p.busy {
            p.outcome = None;
            p.relayout();
        }
        let animating = a.animated() && !p.page_settings;
        if animating {
            p.invalidate_icon();
        }
        // The control strip opening or closing: the log follows it frame by frame.
        if let Some((_, at)) = p.strip_anim {
            if at.elapsed().as_secs_f64() * 1000.0 >= STRIP_MS {
                p.strip_anim = None;
                p.strip_view = p.control.clone();
            } else {
                more = true;
            }
            p.layout();
            p.invalidate();
        }
        // A strip button's tooltip, once the pointer has rested on it.
        if p.tip_text().is_some() && !p.tip_up {
            if p.hover_at.elapsed() >= TIP_DELAY {
                p.tip_up = true;
                p.invalidate();
            } else {
                more = true;
            }
        }
        more || animating || p.note.is_some() || p.copied.is_some() || p.outcome.is_some()
    })
    .unwrap_or(false)
}

fn is_ours(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: plain query; a stale handle returns 0.
    let pid = {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid
    };
    pid == std::process::id()
}

/// Tab in the input while a task runs: the request is lined up (true), not sent to the task.
fn queue_input(edit: HWND) -> bool {
    let text = edit_text(edit).trim().to_string();
    if text.is_empty() || !with(|p| p.busy).unwrap_or(false) {
        return false;
    }
    // SAFETY: clearing our own EDIT.
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(win::wide("").as_ptr()));
    }
    ui::emit(FaceEvent::Queue(text));
    true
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
        p.scroll = 0;
        p.unseen = false;
        if text.eq_ignore_ascii_case("/clear") {
            p.log.clear();
            p.log_ver += 1;
            p.sel = None;
            p.invalidate();
            return Some((text, true, p.card));
        }
        Some((text, false, p.card))
    })
    .flatten();
    match sent {
        Some((_, true, _)) => {}
        // The full chat stays open to show progress; the quick bar gets out of the way.
        Some((text, false, card)) => {
            ui::emit(FaceEvent::Submit(text.replace("\r\n", "\n")));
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

/// Pure: does Up / Down in the input browse the history (rather than move the caret between lines)? Up does
/// when the input is empty or already shows a recalled request, from its first line; Down only while browsing,
/// from the last line.
fn browses_history(up: bool, empty: bool, browsing: bool, caret_line: i32, lines: i32) -> bool {
    if up { (empty || browsing) && caret_line == 0 } else { browsing && caret_line >= lines - 1 }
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

/// The input's selection (UTF-16 offsets).
fn edit_sel(edit: HWND) -> (u32, u32) {
    let (mut start, mut end) = (0u32, 0u32);
    // SAFETY: out-pointers to locals.
    unsafe {
        SendMessageW(edit, EM_GETSEL, Some(WPARAM(&mut start as *mut u32 as usize)), Some(LPARAM(&mut end as *mut u32 as isize)))
    };
    (start, end)
}

/// Put `text` on the clipboard from the chat.
fn copy_to_clipboard(text: &str) -> bool {
    let (popup, _) = hwnds();
    !text.is_empty() && win::set_clipboard_text(popup, text)
}

impl Popup {
    /// The popup's state for its window and input, before fonts, theme and layout.
    fn new(hwnd: HWND, edit: HWND) -> Popup {
        Popup {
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
            log: Log::default(),
            log_ver: 0,
            cache: None,
            scroll: 0,
            scroll_max: Cell::new(0),
            unseen: false,
            avatar: None,
            rects: Rects::default(),
            hover: None,
            pressed: None,
            pulse_since: Instant::now(),
            history: Vec::new(),
            recall: None,
            last_tap: None,
            click_through: false,
            hero: None,
            chat_avatar: None,
            chips: Vec::new(),
            sel: None,
            drag: None,
            clicks: (None, 0, 0, 0),
            pending_link: None,
            log_focus: false,
            strip_focus: None,
            swallow_space: false,
            hover_item: None,
            copied: None,
            input_lines: 1,
            was_active: false,
            fg_at_open: HWND::default(),
            tracking_leave: false,
            pose: foxy_core::Pose::Peek,
            paused: false,
            control: foxy_core::ControlView::default(),
            strip_view: foxy_core::ControlView::default(),
            strip_anim: None,
            strip: StripLayout::default(),
            hover_at: Instant::now(),
            tip_up: false,
            task_status: None,
            target: None,
            phase_since: ("", Instant::now()),
            line: StatusLine::default(),
            status_at: None,
            outcome: None,
            steps: 0,
            step_text: String::new(),
            shown: (Activity::Idle, Instant::now()),
            mode: crate::Mode::default(),
            hover_icon: false,
            heads: Vec::new(),
            mono: None,
            page_settings: false,
        }
    }

    fn activity(&self) -> Activity {
        let outcome = self.outcome.filter(|(_, at)| self.busy || at.elapsed() < OUTCOME_FOR).map(|(ok, _)| ok);
        let (thinking, waiting) = match phase(self.task_status.as_ref().filter(|_| self.busy)) {
            Some((thinking, waiting, _)) => (thinking, waiting),
            None => (self.pose == foxy_core::Pose::Think, false),
        };
        activity(self.mic, self.busy, waiting || crate::card::waiting(), self.paused, thinking, outcome)
    }

    /// Repaint the state fox (header or bar) only.
    fn invalidate_icon(&self) {
        let (cx, cy, r) = if self.card { self.rects.icon } else { (self.rects.avatar.0 + self.rects.avatar.2 / 2, self.rects.avatar.1 + self.rects.avatar.2 / 2, self.rects.avatar.2 / 2) };
        let pad = r + self.px(10.0);
        let rc = RECT { left: cx - pad, top: cy - pad, right: cx + pad + 1, bottom: cy + pad + 1 };
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(&rc), false);
        }
        if let Some(st) = self.rects.head_status {
            // SAFETY: our own window.
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), Some(&st), false);
            }
        }
    }

    /// Save the history a moment from now (many lines often arrive together).
    fn schedule_save(&self) {
        // SAFETY: a timer on our own window.
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_SAVE, 800, None);
        }
    }

    /// Foxy's head in `pose` at `size` px (made once per pose and size).
    fn head(&mut self, pose: foxy_core::Pose, size: i32) -> Option<&Image> {
        if !self.heads.iter().any(|(p, s, _)| *p == pose && *s == size) {
            let img = assets::pose_head(pose, size)?;
            self.heads.retain(|(_, s, _)| *s == size);
            self.heads.push((pose, size, img));
        }
        self.heads.iter().find(|(p, s, _)| *p == pose && *s == size).map(|(_, _, i)| i)
    }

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
        CUE_STYLE.with(|c| c.set((c.get().0, t.muted)));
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
            label_semi: Font::ui(13.0, 600, dpi),
            small: Font::ui(11.0, 600, dpi),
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
        CUE_STYLE.with(|c| c.set((fonts.ui.0.0 as isize, c.get().1)));
        self.fonts = Some(fonts);
        self.cache = None;
        let size = win::scale(18.0, dpi);
        self.avatar = assets::avatar(size).map(|a| (size, a));
        let hero = win::scale(56.0, dpi);
        self.hero = assets::avatar(hero).map(|a| (hero, a));
        self.chat_avatar = assets::avatar(win::scale(22.0, dpi));
        self.mono = Some(Font::mono(13.0, dpi));
        self.heads.clear();
    }

    fn px(&self, dip: f64) -> i32 {
        win::scale(dip, self.dpi)
    }

    /// The input's line height.
    fn line_h(&self) -> i32 {
        self.fonts.as_ref().map_or(self.px(20.0), |f| {
            Dib::new(1, 1).map_or(self.px(20.0), |d| {
                let _s = text::Select::font(d.dc, f.ui.0);
                text::line_height(d.dc)
            })
        })
    }

    /// Extra height for the input's lines beyond the first.
    fn input_extra(&self) -> i32 {
        (self.input_lines.clamp(1, MAX_INPUT_LINES) - 1) * self.line_h()
    }

    fn size(&self) -> (i32, i32) {
        if self.card {
            let work = self.mon.map_or((i32::MAX, i32::MAX), |m| (m.work.w, m.work.h));
            card_size(saved_size(), self.dpi, work)
        } else {
            (self.px(BAR.0), self.px(BAR.1) + self.input_extra())
        }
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
        if show {
            guard::showing(self.hwnd);
        }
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

    /// The input's line count changed: the bar grows or shrinks upwards (its bottom stays), the card's composer
    /// grows into the log.
    fn input_resized(&mut self) {
        if !self.visible {
            return;
        }
        if self.card {
            self.layout();
            self.invalidate();
            return;
        }
        let mut rc = RECT::default();
        // SAFETY: valid out-pointer, our own window.
        let _ = unsafe { GetWindowRect(self.hwnd, &mut rc) };
        let (w, h) = self.size();
        self.layout_for(w, h);
        // SAFETY: our own window; only its size and top change.
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, rc.left, rc.bottom - h, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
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
        let line_h = self.line_h();
        let extra = self.input_extra();
        let mut r = Rects { w, h, ..Default::default() };
        let composer = if self.card {
            let ch = p(CARD_COMPOSER) + extra;
            RECT { left: p(12.0), top: h - p(12.0) - ch, right: w - p(12.0), bottom: h - p(12.0) }
        } else {
            RECT { left: 0, top: 0, right: w, bottom: h }
        };
        r.composer = composer;
        // Buttons and avatar sit on the last line of a growing input (like Claude's composer).
        let base = if self.card { p(CARD_COMPOSER) } else { p(BAR.1) };
        let cy = composer.bottom - base / 2;
        let inset = if self.card { p(12.0) } else { p(16.0) };
        // The bar keeps Foxy's head at its left as the live state indicator; the full chat shows it in its
        // header instead, so its input starts at the composer's edge.
        let av = if self.card { 0 } else { p(20.0) };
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
            let newc = RECT { left: gear.left - p(2.0) - b, top: close.top, right: gear.left - p(2.0), bottom: close.bottom };
            r.close = Some(close);
            r.settings = Some(gear);
            r.new_chat = Some(newc);
            let label = t(mode_msg(self.mode));
            let mw = self.text_width(|f| &f.label, label) + p(40.0);
            let mode = RECT { left: newc.left - p(6.0) - mw, top: hy - p(13.0), right: newc.left - p(6.0), bottom: hy + p(13.0) };
            r.mode = Some(mode);
            r.icon = (p(16.0) + p(14.0), hy, p(14.0));
            let name_x = p(16.0) + p(28.0) + p(10.0);
            let st_left = name_x + self.text_width(|f| &f.semi, "Foxy") + p(10.0);
            r.head_status = (mode.left - p(8.0) > st_left + p(24.0)).then_some(RECT { left: st_left, top: header.top, right: mode.left - p(8.0), bottom: header.bottom });
            // The control strip takes its own room under the header; the log starts below it.
            let full = self.strip_full(w, header.bottom);
            let full_h = full.area.bottom - full.area.top;
            let target = if strip_shows(&self.control) { full_h } else { 0 };
            let shown = match self.strip_anim {
                Some((from, at)) => {
                    let k = (at.elapsed().as_secs_f64() * 1000.0 / STRIP_MS).min(1.0);
                    strip_height(from, target, crate::anim::EASE_OUT.ease(k))
                }
                None => target,
            };
            // A short card (or a tall input) always keeps some of the log: the strip then shows its top part.
            let shown = shown.clamp(0, (composer.top - p(8.0) - header.bottom - p(60.0)).max(0));
            // While it opens or closes, the content slides in from under the header: its bottom (the divider) leads.
            self.strip = full.shifted(if self.strip_anim.is_some() { shown - full_h } else { 0 });
            r.strip = (shown > 0).then_some(RECT { left: 0, top: header.bottom, right: w, bottom: header.bottom + shown });
            r.log = Some(RECT { left: p(16.0), top: header.bottom + shown, right: w - p(16.0), bottom: composer.top - p(8.0) });
        }
        let left = if self.card { composer.left + inset + p(2.0) } else { r.avatar.0 + av + p(10.0) };
        let lines = self.input_lines.clamp(1, MAX_INPUT_LINES);
        let bottom = cy - line_h / 2 + line_h;
        r.edit = RECT { left, top: bottom - lines * line_h, right: right.max(left + p(40.0)), bottom };
        self.rects = r;
        let e = r.edit;
        // SAFETY: positioning our own child; with every line on view, the input shows its first one.
        unsafe {
            let _ = SetWindowPos(self.edit, None, e.left, e.top, e.right - e.left, e.bottom - e.top, SWP_NOACTIVATE | SWP_NOZORDER);
            let count = SendMessageW(self.edit, EM_GETLINECOUNT, None, None).0 as i32;
            if count <= MAX_INPUT_LINES {
                let first = SendMessageW(self.edit, EM_GETFIRSTVISIBLELINE, None, None).0 as isize;
                if first > 0 {
                    SendMessageW(self.edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(-first)));
                }
            }
        }
    }

    fn text_width(&self, pick: impl Fn(&Fonts) -> &Font, s: &str) -> i32 {
        let Some(f) = self.fonts.as_ref() else { return 0 };
        let Some(d) = Dib::new(1, 1) else { return 0 };
        let _s = text::Select::font(d.dc, pick(f).0);
        text::width(d.dc, s)
    }

    /// The strip button the keyboard is on, while it still shows in the full chat.
    fn strip_focused(&self) -> Option<Hot> {
        self.strip_focus.filter(|h| self.card && strip_targets(&self.strip).contains(h))
    }

    /// Tab (Shift+Tab: `back`) from the input or along the strip's buttons; false once the keyboard is back in the
    /// input (or the strip has no buttons).
    fn strip_tab(&mut self, back: bool) -> bool {
        let targets = if self.card { strip_targets(&self.strip) } else { Vec::new() };
        let next = strip_step(&targets, self.strip_focused(), back);
        if next != self.strip_focus {
            self.strip_focus = next;
            self.invalidate();
        }
        next.is_some()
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
        self.unseen = false;
        self.end_drag();
        self.place(false);
        self.update_click_through();
        self.sync_timers();
    }

    /// Foxy's own pointer is over the chat (where it is drawn now; its destination alone never counts): his next
    /// click is meant for what is underneath.
    fn ghost_over(&self) -> bool {
        let mut rc = RECT::default();
        // SAFETY: valid out-pointer, our own window.
        if unsafe { GetWindowRect(self.hwnd, &mut rc) }.is_err() {
            return false;
        }
        let m = self.px(12.0);
        let inside = |(x, y): (i32, i32)| x >= rc.left - m && x < rc.right + m && y >= rc.top - m && y < rc.bottom + m;
        foxy_core::ghost::frame().is_some_and(|f| inside((f.x, f.y))) || self.target.is_some_and(|t| covers(rc, t))
    }

    /// While Foxy works, the chat steps aside when his pointer is over it, so his click lands on what is
    /// underneath; it comes back as soon as the pointer leaves. With the
    /// legacy cursor (he drives the user's own pointer), the full chat steps aside for the whole task. The quick
    /// bar loses the keyboard when it steps aside, so it closes as it always does on losing focus (the draft is
    /// kept); the full chat comes back without taking the focus from the app Foxy works in.
    ///
    /// It used to become click-through by switching WS_EX_LAYERED on. This window draws on a DWM system
    /// backdrop, and a layered window loses it: Windows then showed only the empty rounded frame (the chat)
    /// or a flat grey bar (the quick bar) in the middle of the screen while Foxy acted. Hiding it instead
    /// never changes the kind of window, so there is nothing to lose.
    fn update_click_through(&mut self) {
        let want = if foxy_core::ghost::enabled() {
            steps_aside(self.busy, self.visible, self.ghost_over())
        } else {
            // With the legacy cursor he drives the user's own pointer: any touch of the mouse takes over anyway.
            self.busy && self.visible && self.card
        };
        if want == self.click_through {
            return;
        }
        self.click_through = want;
        // SAFETY: show state of our own window.
        unsafe {
            if want {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            } else if self.visible {
                let _ = ShowWindow(self.hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE);
            }
        }
        if !want && self.visible {
            guard::showing(self.hwnd);
            self.invalidate();
        }
    }

    /// Run the pointer-follow timer only while Foxy works with the shared cursor and the chat is up.
    fn sync_timers(&self) {
        let want = self.busy && self.visible && foxy_core::ghost::enabled();
        // SAFETY: timers on our own window.
        unsafe {
            if want {
                SetTimer(Some(self.hwnd), TIMER_GHOST, GHOST_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_GHOST);
            }
        }
    }

    /// Whether a client point may drag the window: empty areas, not the input or a button.
    fn draggable(&self, x: i32, y: i32) -> bool {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if self.hit(x, y).is_some() || inside(self.rects.edit) {
            return false;
        }
        match (self.card, self.rects.header, self.rects.log) {
            (true, Some(h), _) if inside(h) => true,
            // The log scrolls and selects; the composer frame around the input drags.
            (true, _, Some(l)) if inside(l) => false,
            _ => true,
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hot> {
        if self.page_settings {
            return None;
        }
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
        if inside(self.rects.new_chat) {
            return Some(Hot::NewChat);
        }
        if inside(self.rects.mode) {
            return Some(Hot::Mode);
        }
        if !self.card {
            return None;
        }
        if inside(self.rects.strip) {
            return self.strip.hit(x, y);
        }
        if self.log.entries.is_empty() {
            return self.chips.iter().position(|c| inside(Some(*c))).map(Hot::Suggestion);
        }
        if inside(self.pill_rect()) {
            return Some(Hot::NewPill);
        }
        let (cx, cy) = self.to_content(x, y)?;
        let l = self.cached()?;
        let it = l.item_at(cy)?;
        let within = |r: RECT| cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom;
        if let Some((retry, edit)) = self.user_actions(it) {
            if within(retry) {
                return Some(Hot::Retry(it.id));
            }
            if within(edit) {
                return Some(Hot::Edit(it.id));
            }
        }
        let r = self.copy_rect(it)?;
        within(r).then_some(Hot::Copy(it.id))
    }

    /// The id of your last message, when Retry and Edit apply to it (not while Foxy works).
    fn last_user(&self) -> Option<u64> {
        if self.busy {
            return None;
        }
        self.log.entries.iter().rev().find(|e| e.kind == Kind::User).map(|e| e.id)
    }

    /// Retry and Edit under your last message, in content coordinates (right-aligned under its bubble).
    fn user_actions(&self, it: &chatlog::Item) -> Option<(RECT, RECT)> {
        if it.kind != Kind::User || self.last_user() != Some(it.id) {
            return None;
        }
        let s = self.px(26.0);
        let top = it.top + it.h - self.px(26.0);
        let right = self.rects.log.map_or(0, |l| l.right - l.left);
        let edit = RECT { left: right - s, top, right, bottom: top + s };
        let retry = RECT { left: edit.left - self.px(2.0) - s, top, right: edit.left - self.px(2.0), bottom: top + s };
        Some((retry, edit))
    }

    // --- The conversation: layout, scrolling, selection ------------------------------------------------------

    fn cached(&self) -> Option<&Layout> {
        self.cache.as_ref().map(|c| &c.layout)
    }

    /// How far the content is scrolled down from its top (content y = view y + offset).
    fn offset(&self) -> i32 {
        let m = self.scroll_max.get();
        m - self.scroll.clamp(0, m)
    }

    /// A client point as a content point of the log (None outside the log).
    fn to_content(&self, x: i32, y: i32) -> Option<(i32, i32)> {
        let lr = self.rects.log?;
        (x >= lr.left && x < lr.right && y >= lr.top && y < lr.bottom).then(|| (x - lr.left, y - lr.top + self.offset()))
    }

    /// A client point as a content point, clamped into the log (for drags that leave it).
    fn to_content_clamped(&self, x: i32, y: i32) -> Option<(i32, i32)> {
        let lr = self.rects.log?;
        Some((x.clamp(lr.left, lr.right) - lr.left, y - lr.top + self.offset()))
    }

    /// Lay the conversation out for the log's current width (cached). When it grows while the user is scrolled
    /// up, the view stays on what they were reading.
    fn ensure_layout(&mut self) {
        let Some(lr) = self.rects.log else { return };
        let (lw, lh) = (lr.right - lr.left, lr.bottom - lr.top);
        let key = (lw, self.dpi, self.log_ver);
        if self.cache.as_ref().is_some_and(|c| c.key == key) {
            self.scroll_max.set((self.cached().map_or(0, |l| l.total) - lh).max(0));
            return;
        }
        let old_total = self.cache.as_ref().map(|c| c.layout.total);
        let layout = self.build_layout(lw);
        if let (Some(old), true) = (old_total, self.scroll > 0) {
            self.scroll += layout.total - old;
        }
        self.scroll_max.set((layout.total - lh).max(0));
        self.scroll = self.scroll.clamp(0, self.scroll_max.get());
        if self.scroll == 0 {
            self.unseen = false;
        }
        self.cache = Some(Cached { key, layout });
    }

    fn build_layout(&self, lw: i32) -> Layout {
        let Some(fonts) = self.fonts.as_ref() else { return Layout::default() };
        let Some(d) = Dib::new(1, 1) else { return Layout::default() };
        let p = |dip: f64| win::scale(dip, self.dpi);
        let (gutter, pad, av, actions) = (p(30.0), (p(14.0), p(9.0)), p(22.0), p(28.0));
        let mut items = Vec::with_capacity(self.log.entries.len());
        let mut y = 0;
        let mut prev: Option<Kind> = None;
        let last_user = self.last_user();
        let mono = self.mono.as_ref().map_or(fonts.ui.0, |m| m.0);
        for e in &self.log.entries {
            let (font, width) = match e.kind {
                Kind::User => (fonts.ui.0, lw * 80 / 100 - 2 * pad.0),
                Kind::Ask => (fonts.ui.0, lw - gutter - 2 * pad.0),
                Kind::Code => (mono, lw - gutter - 2 * pad.0),
                Kind::Step => (fonts.label.0, lw - gutter),
                _ => (fonts.ui.0, lw - gutter),
            };
            let _s = text::Select::font(d.dc, font);
            let lh = text::line_height(d.dc);
            // Styled text (bold, inline code) is measured run by run, each in its own font.
            let adv = (!e.spans.is_empty()).then(|| self.advances(d.dc, e, font));
            let base = e.chars.as_ptr() as usize;
            let measure = |c: &[char]| match &adv {
                // `wrap` only ever passes slices of `e.chars`, so the slice's offset finds its characters.
                Some(a) => {
                    let i = (c.as_ptr() as usize - base) / size_of::<char>();
                    a[i..i + c.len()].iter().sum()
                }
                None => text::width_chars(d.dc, c),
            };
            let spans = chatlog::wrap(&e.chars, width.max(p(40.0)), measure);
            let stops: Vec<Vec<i32>> = spans
                .iter()
                .map(|&(a, n)| match &adv {
                    Some(adv) => std::iter::once(0).chain(adv[a..a + n].iter().scan(0, |acc, w| {
                        *acc += w;
                        Some(*acc)
                    })).collect(),
                    None => text::stops(d.dc, &e.chars[a..a + n]),
                })
                .collect();
            let text_w = stops.iter().map(|s| s.last().copied().unwrap_or(0)).max().unwrap_or(0);
            let text_h = lh * spans.len().max(1) as i32;
            y += match (prev, e.kind) {
                (None, _) => 0,
                (Some(Kind::Step), Kind::Step) => p(7.0),
                (Some(Kind::Foxy | Kind::Code), Kind::Code | Kind::Foxy) => p(8.0),
                (Some(Kind::Foxy), _) => p(6.0),
                (Some(a), b) if a == b && b != Kind::User => p(10.0),
                _ => p(18.0),
            };
            let top = y;
            // Your last message keeps a row under it for Retry and Edit.
            let actions_row = if last_user == Some(e.id) { p(28.0) } else { 0 };
            let (x0, y0, h) = match e.kind {
                Kind::User => (lw - (text_w + 2 * pad.0) + pad.0, top + pad.1, text_h + 2 * pad.1 + actions_row),
                Kind::Code => (gutter + pad.0, top + pad.1 + p(4.0), text_h + 2 * pad.1 + p(8.0)),
                Kind::Ask => (gutter + pad.0, top + pad.1, text_h + 2 * pad.1),
                // Foxy's reply keeps a row under it for its copy button.
                Kind::Foxy => (gutter, top + (av - lh).max(0) / 2, text_h.max(av) + actions),
                Kind::Step | Kind::Ok | Kind::Fail => (gutter, top, text_h),
            };
            let lines = spans
                .iter()
                .zip(stops)
                .enumerate()
                .map(|(i, (&(start, len), stops))| Line { start, len, x: x0, y: y0 + i as i32 * lh, h: lh, stops })
                .collect();
            items.push(chatlog::Item { id: e.id, kind: e.kind, top, h, lines });
            y += h;
            prev = Some(e.kind);
        }
        Layout { items, total: y + p(6.0) }
    }

    /// Per-character advances of a styled message: bold runs in the semibold face, code in monospace.
    fn advances(&self, dc: windows::Win32::Graphics::Gdi::HDC, e: &chatlog::Entry, base: windows::Win32::Graphics::Gdi::HFONT) -> Vec<i32> {
        let mut out = Vec::with_capacity(e.chars.len());
        let mut i = 0;
        while i < e.chars.len() {
            let f = self.font_at(e, i, base);
            let mut j = i + 1;
            while j < e.chars.len() && self.font_at(e, j, base) == f && e.chars[j] != '\n' && e.chars[i] != '\n' {
                j += 1;
            }
            let _s = text::Select::font(dc, f);
            let st = text::stops(dc, &e.chars[i..j]);
            out.extend(st.windows(2).map(|w| w[1] - w[0]));
            i = j;
        }
        out
    }

    /// The font of character `i` of a message (by its spans).
    fn font_at(&self, e: &chatlog::Entry, i: usize, base: windows::Win32::Graphics::Gdi::HFONT) -> windows::Win32::Graphics::Gdi::HFONT {
        let Some(fonts) = self.fonts.as_ref() else { return base };
        let mut f = base;
        for sp in e.spans.iter().filter(|s| i >= s.start && i < s.end) {
            match sp.style {
                Style::Code => return self.mono.as_ref().map_or(base, |m| m.0),
                Style::Bold => f = fonts.semi.0,
                Style::Link(_) => {}
            }
        }
        f
    }

    /// The copy button under one of Foxy's replies, in content coordinates.
    fn copy_rect(&self, it: &chatlog::Item) -> Option<RECT> {
        if it.kind == Kind::Code {
            let s = self.px(26.0);
            let right = self.rects.log.map_or(0, |l| l.right - l.left) - self.px(4.0);
            let top = it.top + self.px(4.0);
            return Some(RECT { left: right - s, top, right, bottom: top + s });
        }
        if it.kind != Kind::Foxy {
            return None;
        }
        let last = it.lines.last()?;
        let (s, top) = (self.px(26.0), last.y + last.h + self.px(2.0));
        let left = last.x - self.px(5.0);
        Some(RECT { left, top, right: left + s, bottom: top + s })
    }

    /// The control strip for what it shows now, at its full height, across a card `w` wide from `top`.
    fn strip_full(&self, w: i32, top: i32) -> StripLayout {
        let v = &self.strip_view;
        let state = strip_state(v);
        let label = match state {
            Some(StripState::TookOver) => t(Msg::GiveBack),
            _ => t(Msg::ResumeTask),
        };
        let bw = if state.is_some() { self.text_width(|f| &f.label_semi, label) } else { 0 };
        let m = StripMetrics::new(self.dpi, bw, self.text_width(|f| &f.label, t(Msg::DoNow)));
        strip_layout(0, top, w, state, v.queue.len(), &m)
    }

    /// The tooltip of the strip button under the pointer, and where the button is.
    fn tip_text(&self) -> Option<(RECT, &'static str)> {
        match self.hover? {
            Hot::DoNow(i) => self.strip.rows.get(i).map(|r| (r.do_now, t(Msg::DoNowTip))),
            Hot::Unqueue(i) => self.strip.rows.get(i).map(|r| (r.remove, t(Msg::UnqueueTip))),
            _ => None,
        }
    }

    /// "↓ New messages", centred over the bottom of the log (client coordinates).
    fn pill_rect(&self) -> Option<RECT> {
        if !(self.card && self.unseen && self.scroll > 0) {
            return None;
        }
        let lr = self.rects.log?;
        let w = self.text_width(|f| &f.label, &format!("↓  {}", t(Msg::NewMessages))) + self.px(28.0);
        let h = self.px(30.0);
        let cx = (lr.left + lr.right) / 2;
        Some(RECT { left: cx - w / 2, top: lr.bottom - h - self.px(10.0), right: cx + w / 2, bottom: lr.bottom - self.px(10.0) })
    }

    fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            // SAFETY: releasing our own capture; the drag timer is ours.
            unsafe {
                let _ = ReleaseCapture();
                let _ = KillTimer(Some(self.hwnd), TIMER_DRAG);
            }
        }
    }

    /// A press in the log at client (x, y): start a selection (by characters, words or messages for 1, 2 or 3
    /// clicks), or extend it with Shift.
    fn log_down(&mut self, x: i32, y: i32, shift: bool) {
        self.ensure_layout();
        let Some((cx, cy)) = self.to_content(x, y) else { return };
        let Some(l) = self.cached() else { return };
        let Some(pos) = l.nearest(cx, cy) else { return };
        let link = self.link_at(cx, cy);
        // Double and triple clicks: close in time and place.
        // SAFETY: plain queries.
        let (ms, dx, dy) = unsafe { (GetDoubleClickTime() as u128, GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
        let (t, lx, ly, n) = self.clicks;
        let again = t.is_some_and(|t| t.elapsed().as_millis() <= ms) && (x - lx).abs() <= dx / 2 && (y - ly).abs() <= dy / 2;
        let count = if again { n % 3 + 1 } else { 1 };
        self.clicks = (Some(Instant::now()), x, y, count);
        let entry = self.log.get(pos.id);
        match count {
            2 => {
                let (s, e) = entry.map_or((0, 0), |e| chatlog::word_at(&e.chars, pos.ch));
                let (a, b) = (Pos { id: pos.id, ch: s }, Pos { id: pos.id, ch: e });
                self.sel = Some(Sel { anchor: a, head: b });
                self.drag = Some(Drag::Words(a, b));
            }
            3 => {
                self.sel = self.log.message(pos.id);
                self.drag = Some(Drag::Messages(pos.id));
            }
            _ => {
                self.sel = match (shift, self.sel) {
                    (true, Some(s)) => Some(Sel { anchor: s.anchor, head: pos }),
                    _ => Some(Sel { anchor: pos, head: pos }),
                };
                self.drag = Some(Drag::Chars);
                self.pending_link = if shift { None } else { link };
            }
        }
        if count > 1 {
            self.pending_link = None;
        }
        self.log_focus = true;
        // SAFETY: capture to our own window for the drag.
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate();
    }

    /// The mouse moved with the button down: extend the selection (scrolling when past the log's edge).
    fn log_drag(&mut self, x: i32, y: i32) {
        let Some(drag) = self.drag else { return };
        let Some(lr) = self.rects.log else { return };
        let outside = y < lr.top || y >= lr.bottom;
        // SAFETY: a timer on our own window, killed when the drag ends.
        unsafe {
            if outside {
                SetTimer(Some(self.hwnd), TIMER_DRAG, DRAG_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_DRAG);
            }
        }
        let Some((cx, cy)) = self.to_content_clamped(x, y) else { return };
        let Some(pos) = self.cached().and_then(|l| l.nearest(cx, cy)) else { return };
        let Some(sel) = self.sel else { return };
        let new = match drag {
            Drag::Chars => Sel { anchor: sel.anchor, head: pos },
            Drag::Words(a, b) => {
                let (s, e) = self.log.get(pos.id).map_or((pos.ch, pos.ch), |e| chatlog::word_at(&e.chars, pos.ch));
                let (ws, we) = (Pos { id: pos.id, ch: s }, Pos { id: pos.id, ch: e });
                if ws < a { Sel { anchor: b, head: ws } } else { Sel { anchor: a, head: we.max(b) } }
            }
            Drag::Messages(id) => {
                let (lo, hi) = (id.min(pos.id), id.max(pos.id));
                let end = self.log.get(hi).map_or(0, |e| e.chars.len());
                if pos.id < id {
                    let end_id = self.log.get(id).map_or(0, |e| e.chars.len());
                    Sel { anchor: Pos { id, ch: end_id }, head: Pos { id: lo, ch: 0 } }
                } else {
                    Sel { anchor: Pos { id: lo, ch: 0 }, head: Pos { id: hi, ch: end } }
                }
            }
        };
        if new != sel {
            self.sel = Some(new);
            if !new.is_empty() {
                self.pending_link = None;
            }
            self.invalidate();
        }
    }

    /// The drag timer: keep scrolling towards the mouse while it is above or below the log.
    fn drag_scroll(&mut self) {
        let Some(lr) = self.rects.log else { return };
        let (x, y) = client_cursor(self.hwnd);
        let past = if y < lr.top { y - lr.top } else if y >= lr.bottom { y - lr.bottom + 1 } else { 0 };
        if past == 0 || self.drag.is_none() {
            // SAFETY: our own timer.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_DRAG);
            }
            return;
        }
        let step = (past.abs() / 2).clamp(self.px(4.0), self.px(40.0));
        self.scroll = (self.scroll - past.signum() * step).clamp(0, self.scroll_max.get());
        if self.scroll == 0 {
            self.unseen = false;
        }
        self.log_drag(x, y);
        self.invalidate();
    }

    /// The link under a content point, if any.
    fn link_at(&self, cx: i32, cy: i32) -> Option<String> {
        let (it, line) = self.cached()?.over_text(cx, cy)?;
        let ch = line.at_x(cx);
        let e = self.log.get(it.id)?;
        // A click lands between two characters: the link holds the character under the pointer.
        let under = if line.x_of(ch) > cx { ch.saturating_sub(1) } else { ch };
        Log::links_of(e).into_iter().find(|&(a, b, _)| under >= a && under < b).map(|(_, _, url)| url)
    }

    /// The selected text (empty if nothing is selected).
    fn selected_text(&self) -> String {
        self.sel.and_then(|s| self.log.clamp(s)).map(|s| self.log.copy_text(s)).unwrap_or_default()
    }

    fn select_all(&mut self) {
        self.sel = self.log.all();
        self.log_focus = true;
        self.invalidate();
    }

    // --- Painting ----------------------------------------------------------------------------------------------

    /// Paint the whole window. False when nothing could be drawn (the guard then asks again).
    /// Paint the window; `dirty` is the area Windows asks for (the rest of the frame is not shown, so the
    /// conversation is only drawn when it is in it: the state fox's frames redraw only the header).
    fn paint(&mut self, dc: windows::Win32::Graphics::Gdi::HDC, dirty: RECT) -> bool {
        if self.card {
            self.ensure_layout();
        }
        let a = self.activity();
        let icon_r = if self.card { self.rects.icon.2 } else { self.rects.avatar.2 / 2 };
        let head = self.head(a.pose(), (icon_r * 2).max(1)).cloned();
        let r = self.rects;
        let Some(mut dib) = Dib::new(r.w, r.h) else { return false };
        let Some(fonts) = self.fonts.as_ref() else { return false };
        let t = self.theme;
        let p = |d: f64| win::scale(d, self.dpi) as f32;
        let (w, h) = (dib.w, dib.h);
        let pressed = |hot: Hot| self.pressed == Some(hot) && self.hover == Some(hot);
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
            // Foxy's head shows what he is doing: in the header of the full chat, at the left of the bar.
            let since = self.shown.1.elapsed();
            if self.card {
                let (cx, cy, rad) = r.icon;
                paint_state(px, w, h, head.as_ref(), a, since, self.level, (cx as f32, cy as f32, rad as f32), &t, self.dpi);
            } else if r.avatar.2 > 0 {
                let (x, y, s) = r.avatar;
                let c = (x as f32 + s as f32 / 2.0, y as f32 + s as f32 / 2.0, s as f32 / 2.0);
                paint_state(px, w, h, head.as_ref(), a, since, self.level, c, &t, self.dpi);
            }
            // The mic first: its pulse may brush the send button, never cover it.
            self.paint_mic(px, w, h);
            // Send button.
            // Send, or Stop while Foxy works and there is nothing to add (typing turns it back into Send).
            let (cx, cy, rad) = r.send;
            let stop = self.busy && self.card && !self.has_text;
            let live = self.has_text || stop;
            let color = match (live, self.hover, self.pressed) {
                (false, _, _) => t.muted,
                (true, _, Some(Hot::Send)) => ACCENT_PRESSED,
                (true, Some(Hot::Send), _) => ACCENT_HOVER,
                _ => ACCENT,
            };
            gfx::fill_circle(px, w, h, cx, cy, rad, color, if live { 1.0 } else { 0.55 });
            if stop {
                let q = p(4.5);
                gfx::fill_round_rect(px, w, h, RectF::new(cx - q, cy - q, 2.0 * q, 2.0 * q), p(1.5), ON_ACCENT, 1.0);
            } else {
                let (a, s) = (p(5.0), p(1.8));
                gfx::stroke_line(px, w, h, (cx, cy + a), (cx, cy - a), s, ON_ACCENT, 1.0);
                gfx::stroke_line(px, w, h, (cx - a * 0.85, cy - a * 0.15), (cx, cy - a), s, ON_ACCENT, 1.0);
                gfx::stroke_line(px, w, h, (cx + a * 0.85, cy - a * 0.15), (cx, cy - a), s, ON_ACCENT, 1.0);
            }
            if let Some(m) = r.mode {
                let rf = RectF::new(m.left as f32, m.top as f32, (m.right - m.left) as f32, (m.bottom - m.top) as f32);
                let hot = self.hover == Some(Hot::Mode);
                if hot {
                    gfx::fill_round_rect(px, w, h, rf, rf.h / 2.0, if pressed(Hot::Mode) { t.border } else { t.raised }, 1.0);
                }
                // Guide (never acts) and Drive (uses your mouse) are worth seeing at a glance.
                let ring = if self.mode == crate::Mode::AskFirst { t.border } else { ACCENT };
                gfx::stroke_round_rect(px, w, h, rf, rf.h / 2.0, 1.0, ring, 1.0);
            }
            for (rc, hot) in [(r.settings, Hot::Settings), (r.close, Hot::Close), (r.new_chat, Hot::NewChat)] {
                if let (Some(b), true) = (rc, self.hover == Some(hot)) {
                    let rf = RectF::new(b.left as f32, b.top as f32, (b.right - b.left) as f32, (b.bottom - b.top) as f32);
                    gfx::fill_round_rect(px, w, h, rf, p(6.0), if pressed(hot) { t.border } else { t.raised }, 1.0);
                }
            }
            if let Some(s) = r.stop {
                let rf = RectF::new(s.left as f32, s.top as f32, (s.right - s.left) as f32, (s.bottom - s.top) as f32);
                if self.hover == Some(Hot::Stop) {
                    gfx::fill_round_rect(px, w, h, rf, p(8.0), DANGER, if pressed(Hot::Stop) { 0.24 } else { 0.12 });
                }
                gfx::stroke_round_rect(px, w, h, rf, p(8.0), 1.0, DANGER, 1.0);
            }
        }
        let dcm = dib.dc;
        if let Some(s) = r.stop {
            text::draw_line(dcm, fonts.label.0, i18n::t(Msg::Stop), s, DANGER, DT_CENTER);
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
                text::draw_line(dcm, fonts.glyph.0, "\u{E720}", glyph_rc, color, DT_CENTER);
            }
            Mic::Listening => {
                text::draw_line(dcm, fonts.icons.0, "\u{E71A}", glyph_rc, ON_ACCENT, DT_CENTER);
            }
            Mic::Transcribing => {}
        }
        if let Some(hd) = r.header {
            let x = (p(16.0) + p(28.0) + p(10.0)) as i32;
            let name_w = {
                let _s = text::Select::font(dcm, fonts.semi.0);
                text::width(dcm, "Foxy")
            };
            let name = RECT { left: x, top: hd.top, right: x + name_w + 2, bottom: hd.bottom };
            text::draw_line(dcm, fonts.semi.0, "Foxy", name, t.text, DT_LEFT);
            // A status line only when it says something; the fox itself shows the rest.
            let live = phase(self.task_status.as_ref().filter(|_| self.busy)).and_then(|(_, _, line)| line);
            let (kind, since) = self.phase_since;
            let secs = if self.busy && self.task_status.is_some() { since.elapsed().as_secs() } else { 0 };
            let full = header_status(a, i18n::t(self.until), self.steps, &self.step_text, live.as_deref()).map(|l| gentle_line(kind, secs, l));
            // The model's thoughts change every moment: the header just says it thinks (with the time), and the
            // empty input below shows the thought itself, across the whole width.
            let short = full.as_ref().map(|l| if kind == "reasoning" && self.busy { i18n::t(Msg::StatusThinking).to_string() } else { l.clone() });
            self.line.set(short, kind);
            let cue = if self.busy && a != Activity::Waiting { full.unwrap_or_default() } else { String::new() };
            if LIVE_CUE.with(|c| *c.borrow() != cue) {
                LIVE_CUE.with(|c| *c.borrow_mut() = cue);
                if CUE_MANUAL.with(Cell::get) {
                    // SAFETY: repaint our own input (it draws the cue).
                    unsafe {
                        let _ = InvalidateRect(Some(self.edit), None, true);
                    }
                }
            }
            if let Some(st) = r.head_status {
                let color = match a {
                    Activity::Listening | Activity::Waiting if t.dark => ACCENT,
                    Activity::Listening | Activity::Waiting => ACCENT_PRESSED,
                    _ => t.secondary,
                };
                // The new line slides up into place as the old one leaves (a new phase), or they crossfade (the
                // model's next thought), over 180 ms; the bar behind is the header's surface.
                let k = (self.line.changed.elapsed().as_secs_f64() / 0.18).min(1.0);
                let e = crate::anim::EASE_OUT.ease(k) as f32;
                let rise = if self.line.slide { p(7.0) } else { 0.0 };
                let bg = t.surface;
                let lh = st.bottom - st.top;
                let shift = |r: RECT, dy: f32| RECT { top: r.top + dy as i32, bottom: r.top + dy as i32 + lh, ..r };
                let _clip = text::Clip::new(dcm, st);
                if k < 1.0
                    && let Some(old) = &self.line.prev
                {
                    text::draw_line(dcm, fonts.label.0, old, shift(st, -rise * e), theme::mix(color, bg, e), DT_LEFT | DT_END_ELLIPSIS);
                }
                if let Some(cur) = &self.line.now {
                    let note = elapsed_note(kind, secs);
                    let note_w = note.as_deref().map_or(0, |n| {
                        let _s = text::Select::font(dcm, fonts.label.0);
                        text::width(dcm, n) + p(6.0) as i32
                    });
                    let line_w = {
                        let _s = text::Select::font(dcm, fonts.label.0);
                        text::width(dcm, cur)
                    };
                    let at = shift(st, rise * (1.0 - e));
                    let fg = theme::mix(bg, color, e);
                    let text_rc = RECT { right: (st.right - note_w).max(st.left), ..at };
                    text::draw_line(dcm, fonts.label.0, cur, text_rc, fg, DT_LEFT | DT_END_ELLIPSIS);
                    if let Some(n) = note {
                        let x = (st.left + line_w + p(6.0) as i32).min(text_rc.right + p(6.0) as i32);
                        text::draw_line(dcm, fonts.label.0, &n, RECT { left: x, ..at }, theme::mix(bg, t.muted, e), DT_LEFT);
                    }
                }
                if let Some(at) = self.status_at.take() {
                    crate::perf::frame("status", at);
                }
            }
            if let Some(m) = r.mode {
                let label = RECT { left: m.left + p(12.0) as i32, top: m.top, right: m.right - p(26.0) as i32, bottom: m.bottom };
                let c = if self.hover == Some(Hot::Mode) { t.text } else { t.secondary };
                text::draw_line(dcm, fonts.label.0, i18n::t(mode_msg(self.mode)), label, c, DT_LEFT | DT_END_ELLIPSIS);
                let chev = RECT { left: m.right - p(24.0) as i32, top: m.top + 1, right: m.right - p(8.0) as i32, bottom: m.bottom + 1 };
                text::draw_line(dcm, fonts.icons.0, "\u{E70D}", chev, c, DT_CENTER);
            }
            // New chat (+), Settings (gear) and close (×) glyphs from the system icon font.
            for (rc, glyph, hot) in [(r.new_chat, "\u{E710}", Hot::NewChat), (r.settings, "\u{E713}", Hot::Settings), (r.close, "\u{E8BB}", Hot::Close)] {
                if let Some(rc) = rc {
                    let color = if self.hover == Some(hot) { t.text } else { t.secondary };
                    text::draw_line(dcm, fonts.icons.0, glyph, rc, color, DT_CENTER);
                }
            }
        }
        if let Some(lr) = r.log
            && lr.left < dirty.right
            && dirty.left < lr.right
            && lr.top < dirty.bottom
            && dirty.top < lr.bottom
        {
            self.paint_log(&mut dib, lr);
        }
        if self.card {
            self.paint_strip(&mut dib);
            if let Some((anchor, tip)) = self.tip_text().filter(|_| self.tip_up) {
                self.paint_tip(&mut dib, anchor, tip);
            }
        }
        // The fox's tooltip: what he is doing, in words.
        if self.hover_icon && self.card {
            let tip = i18n::t(a.tip());
            let (cx, _, rad) = r.icon;
            let tw = {
                let _s = text::Select::font(dib.dc, fonts.label.0);
                text::width(dib.dc, tip)
            } + p(20.0) as i32;
            let top = r.header.map_or(0, |hd| hd.bottom) + p(2.0) as i32;
            let rc = RECT { left: (cx - rad).max(p(6.0) as i32), top, right: (cx - rad).max(p(6.0) as i32) + tw, bottom: top + p(26.0) as i32 };
            let rf = RectF::new(rc.left as f32, rc.top as f32, tw as f32, (rc.bottom - rc.top) as f32);
            let (bw, bh) = (dib.w, dib.h);
            gfx::shadow(dib.px(), bw, bh, rf, p(6.0), p(2.0), p(8.0), 0x000000, if t.dark { 0.35 } else { 0.12 });
            gfx::fill_round_rect(dib.px(), bw, bh, rf, p(6.0), t.raised, 1.0);
            gfx::stroke_round_rect(dib.px(), bw, bh, rf, p(6.0), 1.0, t.border, 1.0);
            text::draw_line(dib.dc, fonts.label.0, tip, rc, t.text, DT_CENTER);
        }
        // SAFETY: copy the finished frame to the window.
        unsafe { BitBlt(dc, 0, 0, w, h, Some(dib.dc), 0, 0, SRCCOPY) }.is_ok()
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
        text::draw_line(log.dc, fonts.serif.0, i18n::t(Msg::ChatEmpty), title, t.text, DT_CENTER);
        y += p(24.0) + p(18.0);
        let mut chips = Vec::new();
        for (i, s) in SUGGESTIONS.iter().enumerate() {
            let rc = RECT { left: 0, top: y, right: lw, bottom: y + chip_h };
            let rf = RectF::new(0.5, y as f32 + 0.5, lw as f32 - 1.0, chip_h as f32 - 1.0);
            let hot = self.hover == Some(Hot::Suggestion(i));
            let down = hot && self.pressed == Some(Hot::Suggestion(i));
            let fill = if down { theme::mix(t.raised, t.border, 0.7) } else { t.raised };
            gfx::fill_round_rect(log.px(), bw, bh, rf, p(10.0) as f32, fill, if hot { 1.0 } else { 0.6 });
            gfx::stroke_round_rect(log.px(), bw, bh, rf, p(10.0) as f32, 1.0, if hot { ACCENT } else { t.border }, 1.0);
            let label = RECT { left: p(14.0), top: y, right: lw - p(14.0), bottom: y + chip_h };
            text::draw_line(log.dc, fonts.label.0, i18n::t(*s), label, if hot { t.text } else { t.secondary }, DT_LEFT | DT_END_ELLIPSIS);
            chips.push(RECT { left: rc.left + lr.left, top: rc.top + lr.top, right: rc.right + lr.left, bottom: rc.bottom + lr.top });
            y += chip_h + gap;
        }
        CHIPS.with(|c| *c.borrow_mut() = chips);
    }

    /// The conversation, bottom-aligned and scrolled: your messages in soft bubbles on the right, Foxy's replies
    /// beside his avatar (with a copy button on hover), his steps as a quiet timeline, results with a badge,
    /// approvals as a highlighted card; the selection behind the text, links in orange.
    fn paint_entries(&self, log: &mut Dib, lw: i32, lh: i32) {
        let (Some(fonts), t) = (self.fonts.as_ref(), self.theme) else { return };
        let Some(layout) = self.cached() else { return };
        let p = |d: f64| win::scale(d, self.dpi);
        let gutter = p(30.0);
        let pad = (p(14.0), p(9.0));
        let off = self.offset();
        let dot_x = p(22.0) as f32 / 2.0;
        let (bw, bh) = (log.w, log.h);
        let visible = |it: &chatlog::Item| it.top - off + it.h >= 0 && it.top - off <= lh;
        let sel = self.sel.and_then(|s| self.log.clamp(s));
        let link_color = if t.dark { ACCENT } else { ACCENT_PRESSED };
        // Shapes first (bubbles, dots, badges, avatars, the selection), then the text on top.
        {
            let px = log.px();
            for (i, it) in layout.items.iter().enumerate() {
                if !visible(it) {
                    continue;
                }
                let top = (it.top - off) as f32;
                let hf = it.h as f32;
                let first = it.lines.first();
                let mid = first.map_or(top, |l| (l.y - off) as f32 + l.h as f32 / 2.0);
                match it.kind {
                    Kind::User => {
                        let wtxt = it.lines.iter().map(Line::w).max().unwrap_or(0);
                        let w = (wtxt + 2 * pad.0) as f32;
                        let bubble_h = it.lines.len().max(1) as f32 * it.lines.first().map_or(0, |l| l.h) as f32 + 2.0 * pad.1 as f32;
                        gfx::fill_round_rect(px, bw, bh, RectF::new(lw as f32 - w, top, w, bubble_h), p(16.0) as f32, t.raised, 1.0);
                        if let Some((retry, edit)) = self.user_actions(it).filter(|_| self.hover_item == Some(it.id)) {
                            for (rc, hot) in [(retry, Hot::Retry(it.id)), (edit, Hot::Edit(it.id))] {
                                if self.hover == Some(hot) {
                                    let d = if self.pressed == Some(hot) { t.border } else { theme::mix(t.surface, t.border, 0.6) };
                                    let rf = RectF::new(rc.left as f32, (rc.top - off) as f32, (rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32);
                                    gfx::fill_round_rect(px, bw, bh, rf, p(6.0) as f32, d, 1.0);
                                }
                            }
                        }
                    }
                    Kind::Code => {
                        let r = RectF::new(gutter as f32, top, (lw - gutter) as f32, hf);
                        gfx::fill_round_rect(px, bw, bh, r, p(10.0) as f32, theme::mix(t.surface, t.border, if t.dark { 0.45 } else { 0.3 }), 1.0);
                        gfx::stroke_round_rect(px, bw, bh, r, p(10.0) as f32, 1.0, t.border, 1.0);
                    }
                    Kind::Foxy if !self.log.get(it.id).is_some_and(|e| e.cont) => {
                        if let Some(img) = self.chat_avatar.as_ref() {
                            gfx::blit(px, bw, bh, img, 0, top as i32, 256);
                        }
                    }
                    Kind::Foxy => {}
                    Kind::Step => {
                        // Join consecutive steps with a hairline so they read as one run of work.
                        if let Some(next) = layout.items.get(i + 1).filter(|n| n.kind == Kind::Step) {
                            let next_mid = next.lines.first().map_or(0.0, |l| (l.y - off) as f32 + l.h as f32 / 2.0);
                            gfx::fill_round_rect(px, bw, bh, RectF::new(dot_x - 0.5, mid, 1.0, next_mid - mid), 0.5, t.border, 1.0);
                        }
                        gfx::fill_circle(px, bw, bh, dot_x, mid, p(3.0) as f32, t.muted, 1.0);
                    }
                    Kind::Ok | Kind::Fail => {
                        let c = if it.kind == Kind::Ok { ACCENT } else { DANGER };
                        gfx::fill_circle(px, bw, bh, dot_x, mid, p(8.0) as f32, c, 1.0);
                    }
                    Kind::Ask => {
                        let r = RectF::new(gutter as f32, top, (lw - gutter) as f32, hf);
                        gfx::fill_round_rect(px, bw, bh, r, p(12.0) as f32, ACCENT, 0.10);
                        gfx::stroke_round_rect(px, bw, bh, r, p(12.0) as f32, 1.0, ACCENT, 0.55);
                        gfx::fill_circle(px, bw, bh, dot_x, mid, p(8.0) as f32, ACCENT, 1.0);
                    }
                }
                // Inline code sits on a soft chip.
                if let Some(e) = self.log.get(it.id) {
                    for sp in e.spans.iter().filter(|s| s.style == Style::Code) {
                        for l in &it.lines {
                            let (a, b) = (sp.start.max(l.start), sp.end.min(l.start + l.len));
                            if a < b {
                                let (x1, x2) = (l.x_of(a), l.x_of(b));
                                let rf = RectF::new(x1 as f32 - p(3.0) as f32, (l.y - off) as f32 + 1.0, (x2 - x1 + p(6.0)) as f32, l.h as f32 - 2.0);
                                gfx::fill_round_rect(px, bw, bh, rf, p(4.0) as f32, theme::mix(t.surface, t.border, 0.55), 1.0);
                            }
                        }
                    }
                }
                // The selection, line by line (a little past a line's end when it runs on into the next).
                let len = self.log.get(it.id).map_or(0, |e| e.chars.len());
                if let Some((sa, se)) = sel.and_then(|s| s.range_in(it.id, len)) {
                    for l in &it.lines {
                        let (a, b) = (sa.max(l.start), se.min(l.start + l.len));
                        let runs_on = se > l.start + l.len;
                        if a < b || (runs_on && sa <= l.start + l.len) {
                            let x1 = l.x_of(a);
                            let x2 = l.x_of(b.max(a)) + if runs_on { p(4.0) } else { 0 };
                            gfx::fill_rect(px, bw, bh, x1, l.y - off, (x2 - x1).max(1), l.h, t.selection);
                        }
                    }
                }
                // Foxy's copy button: on hover, or with its check mark just after a copy.
                if let Some(r) = self.copy_rect(it) {
                    let copied = self.copied.is_some_and(|(id, _)| id == it.id);
                    if self.hover == Some(Hot::Copy(it.id)) && !copied {
                        let d = if self.pressed == Some(Hot::Copy(it.id)) { t.border } else { theme::mix(t.surface, t.border, 0.6) };
                        let rf = RectF::new(r.left as f32, (r.top - off) as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
                        gfx::fill_round_rect(px, bw, bh, rf, p(6.0) as f32, d, 1.0);
                    }
                }
            }
        }
        use windows::Win32::Graphics::Gdi::{DT_SINGLELINE, DT_VCENTER};
        let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        for it in &layout.items {
            if !visible(it) {
                continue;
            }
            let Some(e) = self.log.get(it.id) else { continue };
            let first = it.lines.first();
            let badge = |l: Option<&Line>| {
                let mid = l.map_or(it.top - off, |l| l.y - off + l.h / 2);
                RECT { left: dot_x as i32 - p(8.0), top: mid - p(8.0), right: dot_x as i32 + p(8.0), bottom: mid + p(8.0) }
            };
            match it.kind {
                Kind::Ok | Kind::Fail => {
                    let glyph = if it.kind == Kind::Ok { "\u{E73E}" } else { "\u{E7BA}" };
                    text::draw_line(log.dc, fonts.icons.0, glyph, badge(first), ON_ACCENT, center);
                }
                Kind::Ask => text::draw_line(log.dc, fonts.icons.0, "\u{E9CE}", badge(first), ON_ACCENT, center),
                _ => {}
            }
            let mono = self.mono.as_ref().map_or(fonts.ui.0, |m| m.0);
            let (font, color) = match it.kind {
                Kind::Step => (fonts.label.0, t.secondary),
                Kind::Code => (mono, t.text),
                _ => (fonts.ui.0, t.text),
            };
            let links: Vec<(usize, usize)> = Log::links_of(e).into_iter().map(|(a, b, _)| (a, b)).collect();
            for l in &it.lines {
                // Plain, styled and link runs of this line.
                let mut cuts = vec![l.start, l.start + l.len];
                for (a, b) in links.iter().copied().chain(e.spans.iter().map(|s| (s.start, s.end))) {
                    for c in [a, b] {
                        if c > l.start && c < l.start + l.len {
                            cuts.push(c);
                        }
                    }
                }
                cuts.sort_unstable();
                cuts.dedup();
                for pair in cuts.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    if a >= b {
                        continue;
                    }
                    let is_link = links.iter().any(|&(s, e)| a >= s && b <= e);
                    let run: String = e.chars[a..b].iter().collect();
                    let x = l.x_of(a);
                    let run_font = if e.spans.is_empty() { font } else { self.font_at(e, a, font) };
                    text::draw_run(log.dc, run_font, &run, x, l.y - off, l.h, if is_link { link_color } else { color });
                    if is_link {
                        let x2 = l.x_of(b);
                        gfx::fill_rect(log.px(), bw, bh, x, l.y - off + l.h - p(3.0), x2 - x, 1, link_color);
                    }
                }
            }
            // Retry and Edit under your last message, on hover.
            if let Some((retry, edit)) = self.user_actions(it).filter(|_| self.hover_item == Some(it.id)) {
                for (rc, glyph, hot) in [(retry, "\u{E72C}", Hot::Retry(it.id)), (edit, "\u{E70F}", Hot::Edit(it.id))] {
                    let rc = RECT { top: rc.top - off, bottom: rc.bottom - off, ..rc };
                    let c = if self.hover == Some(hot) { t.text } else { t.muted };
                    text::draw_line(log.dc, fonts.icons.0, glyph, rc, c, center);
                }
            }
            // When it was said, on hover.
            if self.hover_item == Some(it.id) && e.at > 0 && matches!(it.kind, Kind::User | Kind::Foxy | Kind::Ok | Kind::Fail) {
                let when = win::clock(e.at);
                let lh = it.lines.first().map_or(p(20.0), |l| l.h);
                let rc = match it.kind {
                    Kind::User => {
                        let wtxt = it.lines.iter().map(Line::w).max().unwrap_or(0);
                        let right = lw - wtxt - 2 * pad.0 - p(8.0);
                        RECT { left: right - p(140.0), top: it.top - off + pad.1, right, bottom: it.top - off + pad.1 + lh }
                    }
                    Kind::Foxy => {
                        let last = it.lines.last();
                        let top = last.map_or(it.top, |l| l.y + l.h) - off + p(2.0);
                        let left = last.map_or(gutter, |l| l.x) + p(26.0);
                        RECT { left, top, right: left + p(160.0), bottom: top + p(26.0) }
                    }
                    _ => RECT { left: lw - p(140.0), top: it.top - off, right: lw, bottom: it.top - off + lh },
                };
                let copied = self.copied.is_some_and(|(id, _)| id == it.id);
                if !copied {
                    let align = if it.kind == Kind::Foxy { DT_LEFT } else { DT_RIGHT };
                    text::draw_line(log.dc, fonts.label.0, &when, rc, t.muted, align);
                }
            }
            // The copy button's glyph, or "✓ Copied".
            if let Some(r) = self.copy_rect(it) {
                let r = RECT { top: r.top - off, bottom: r.bottom - off, ..r };
                let copied = self.copied.is_some_and(|(id, _)| id == it.id);
                if copied {
                    text::draw_line(log.dc, fonts.icons.0, "\u{E73E}", r, t.secondary, center);
                    let label = RECT { left: r.right, top: r.top, right: r.right + p(120.0), bottom: r.bottom };
                    text::draw_line(log.dc, fonts.label.0, i18n::t(Msg::Copied), label, t.secondary, DT_LEFT);
                } else if self.hover_item == Some(it.id) {
                    let c = if self.hover == Some(Hot::Copy(it.id)) { t.text } else { t.muted };
                    text::draw_line(log.dc, fonts.icons.0, "\u{E8C8}", r, c, center);
                }
            }
        }
    }

    /// The control strip under the header: the state row (amber dot "Paused", a hand "You took over", or
    /// "Stopped", with the task and its button), then "Up next" with the queued requests (Do now and ✕ on hover)
    /// and the hairline divider. Painted whole into its own DIB, then the part that shows is copied in, so it
    /// slides out from under the header as it opens.
    fn paint_strip(&self, dib: &mut Dib) {
        let (Some(fonts), Some(clip)) = (self.fonts.as_ref(), self.rects.strip) else { return };
        let sl = &self.strip;
        let (sw, sh) = (sl.area.right - sl.area.left, sl.area.bottom - sl.area.top);
        let Some(mut s) = Dib::new(sw, sh).filter(|_| sh > 0 && sw > 0) else { return };
        let t = self.theme;
        let p = |d: f64| win::scale(d, self.dpi) as f32;
        let (bw, bh) = (s.w, s.h);
        // Strip-local rects.
        let (ox, oy) = (sl.area.left, sl.area.top);
        let o = |r: RECT| RECT { left: r.left - ox, top: r.top - oy, right: r.right - ox, bottom: r.bottom - oy };
        let rf = |r: RECT| RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let pressed = |hot: Hot| self.pressed == Some(hot) && self.hover == Some(hot);
        // Text on the accent: the near-black ink, readable on Foxy orange in both themes.
        let ink = theme::LIGHT.text;
        let accent_text = if t.dark { ACCENT } else { ACCENT_PRESSED };
        let hover_fill = theme::mix(t.surface, t.border, if t.dark { 0.55 } else { 0.5 });
        let focus = self.strip_focused();
        let lit = |hot: Hot| self.hover == Some(hot) || focus == Some(hot);
        let row_hot = |i: usize| {
            [self.hover, focus].iter().any(|h| matches!(h, Some(Hot::Queued(j) | Hot::DoNow(j) | Hot::Unqueue(j)) if *j == i))
        };
        gfx::clear(s.px(), t.surface);
        // Shapes first.
        if let Some(st) = sl.state {
            let b = o(st.button);
            let ic = o(st.icon);
            let (cx, cy) = ((ic.left + ic.right) as f32 / 2.0, (ic.top + ic.bottom) as f32 / 2.0);
            match st.kind {
                StripState::Paused => gfx::fill_circle(s.px(), bw, bh, cx, cy, p(4.0), AMBER, 1.0),
                StripState::Stopped => {
                    let q = p(4.0);
                    gfx::fill_round_rect(s.px(), bw, bh, RectF::new(cx - q, cy - q, 2.0 * q, 2.0 * q), p(1.5), t.muted, 1.0);
                }
                StripState::TookOver => {}
            }
            let hot = lit(Hot::Resume);
            if st.kind == StripState::Stopped {
                // Secondary: outlined, a soft fill on hover.
                if hot {
                    gfx::fill_round_rect(s.px(), bw, bh, rf(b), p(8.0), if pressed(Hot::Resume) { t.border } else { hover_fill }, 1.0);
                }
                gfx::stroke_round_rect(s.px(), bw, bh, rf(b), p(8.0), 1.0, if hot { theme::mix(t.border, t.muted, 0.5) } else { t.border }, 1.0);
            } else {
                let fill = if pressed(Hot::Resume) { ACCENT_PRESSED } else if hot { ACCENT_HOVER } else { ACCENT };
                gfx::fill_round_rect(s.px(), bw, bh, rf(b), p(8.0), fill, 1.0);
            }
        }
        for (i, r) in sl.rows.iter().enumerate() {
            if row_hot(i) {
                gfx::fill_round_rect(s.px(), bw, bh, rf(o(r.row)), p(8.0), hover_fill, 1.0);
                for hot in [Hot::DoNow(i), Hot::Unqueue(i)] {
                    if lit(hot) {
                        let at = if hot == Hot::DoNow(i) { r.do_now } else { r.remove };
                        let fill = if pressed(hot) { theme::mix(t.border, t.muted, 0.35) } else { t.border };
                        gfx::fill_round_rect(s.px(), bw, bh, rf(o(at)), p(6.0), fill, 1.0);
                    }
                }
            }
            let bg = if row_hot(i) { hover_fill } else { t.surface };
            let b = o(r.badge);
            let (cx, cy) = ((b.left + b.right) as f32 / 2.0, (b.top + b.bottom) as f32 / 2.0);
            let badge = theme::mix(bg, t.border, if row_hot(i) { 1.0 } else { 0.9 });
            gfx::fill_circle(s.px(), bw, bh, cx, cy, (b.right - b.left) as f32 / 2.0, badge, 1.0);
        }
        // The keyboard's ring: Foxy orange, a little outside the button.
        let ring = match focus {
            Some(Hot::Resume) => sl.state.map(|st| (st.button, 8.0)),
            Some(Hot::DoNow(i)) => sl.rows.get(i).map(|r| (r.do_now, 6.0)),
            Some(Hot::Unqueue(i)) => sl.rows.get(i).map(|r| (r.remove, 6.0)),
            _ => None,
        };
        if let Some((r, radius)) = ring {
            let g = p(3.0);
            let r = rf(o(r));
            let r = RectF::new(r.x - g, r.y - g, r.w + 2.0 * g, r.h + 2.0 * g);
            gfx::stroke_round_rect(s.px(), bw, bh, r, p(radius) + g, p(2.0), ACCENT, 1.0);
        }
        // The hairline under the strip, across the whole card like the header's.
        gfx::fill_rect(s.px(), bw, bh, 0, sh - 1, sw, 1, t.border);
        // Then the words and glyphs.
        let dc = s.dc;
        let width = |font: windows::Win32::Graphics::Gdi::HFONT, text: &str| {
            let _s = text::Select::font(dc, font);
            text::width(dc, text)
        };
        if let Some(st) = sl.state {
            let (label, button) = match st.kind {
                StripState::Paused => (i18n::t(Msg::ControlPaused), i18n::t(Msg::ResumeTask)),
                StripState::TookOver => (i18n::t(Msg::ControlTookOver), i18n::t(Msg::GiveBack)),
                StripState::Stopped => (i18n::t(Msg::ControlStopped), i18n::t(Msg::ResumeTask)),
            };
            // You took over: the pointer is yours.
            if st.kind == StripState::TookOver {
                text::draw_line(dc, fonts.icons.0, "\u{E8B0}", o(st.icon), t.secondary, DT_CENTER);
            }
            // "Paused · the task", the task taking what room is left, ellipsised.
            let tr = o(st.text);
            let lw = width(fonts.label_semi.0, label).min(tr.right - tr.left);
            text::draw_line(dc, fonts.label_semi.0, label, RECT { right: tr.left + lw + 2, ..tr }, t.secondary, DT_LEFT);
            if let Some(goal) = strip_goal(&self.strip_view, st.kind) {
                let dot_l = tr.left + lw + p(6.0) as i32;
                let dot_w = width(fonts.label.0, "·");
                if dot_l + dot_w + p(6.0) as i32 + p(24.0) as i32 <= tr.right {
                    text::draw_line(dc, fonts.label.0, "·", RECT { left: dot_l, right: dot_l + dot_w + 2, ..tr }, t.muted, DT_LEFT);
                    let gl = dot_l + dot_w + p(6.0) as i32;
                    text::draw_line(dc, fonts.label.0, &goal, RECT { left: gl, ..tr }, t.text, DT_LEFT | DT_END_ELLIPSIS);
                }
            }
            // The button: play glyph and label, centred together.
            let b = o(st.button);
            let (fg, glyph_c) = if st.kind == StripState::Stopped { (t.text, accent_text) } else { (ink, ink) };
            let (gw, gap) = (p(12.0) as i32, p(6.0) as i32);
            let bl = width(fonts.label_semi.0, button).min(b.right - b.left - gw - gap - p(16.0) as i32).max(0);
            let x = b.left + ((b.right - b.left) - (gw + gap + bl)) / 2;
            text::draw_line(dc, fonts.icons.0, "\u{F5B0}", RECT { left: x, right: x + gw, top: b.top + 1, bottom: b.bottom + 1 }, glyph_c, DT_CENTER);
            let label_rc = RECT { left: x + gw + gap, right: x + gw + gap + bl + 2, ..b };
            text::draw_line(dc, fonts.label_semi.0, button, label_rc, fg, DT_LEFT | DT_END_ELLIPSIS);
        }
        if let Some(c) = sl.caption {
            text::draw_line(dc, fonts.label.0, i18n::t(Msg::UpNext), o(c), t.muted, DT_LEFT | DT_END_ELLIPSIS);
        }
        for (i, (r, q)) in sl.rows.iter().zip(&self.strip_view.queue).enumerate() {
            let hot = row_hot(i);
            text::draw_line(dc, fonts.small.0, &(i + 1).to_string(), o(r.badge), if hot { t.text } else { t.secondary }, DT_CENTER);
            let words = q.replace(['\n', '\r', '\t'], " ");
            text::draw_line(dc, fonts.label.0, words.trim(), o(if hot { r.text_hover } else { r.text }), t.text, DT_LEFT | DT_END_ELLIPSIS);
            if hot {
                let dn = lit(Hot::DoNow(i));
                let c = if dn { t.text } else { t.secondary };
                text::draw_line(dc, fonts.label.0, i18n::t(Msg::DoNow), o(r.do_now), c, DT_CENTER | DT_END_ELLIPSIS);
                let x = lit(Hot::Unqueue(i));
                let xr = o(r.remove);
                let c = if x { t.text } else { t.secondary };
                text::draw_line(dc, fonts.icons.0, "\u{E711}", RECT { top: xr.top + 1, bottom: xr.bottom + 1, ..xr }, c, DT_CENTER);
            }
        }
        if let Some((m, n)) = sl.more {
            text::draw_line(dc, fonts.label.0, &i18n::tf(Msg::QueueMore, &[("n", &n)]), o(m), t.muted, DT_LEFT | DT_END_ELLIPSIS);
        }
        // Only what shows now: the strip's bottom part while it slides out from under the header.
        let top = clip.top.max(sl.area.top);
        let bottom = clip.bottom.min(sl.area.bottom);
        if bottom <= top {
            return;
        }
        let from = (top - sl.area.top) as usize * sw as usize;
        let to = (bottom - sl.area.top) as usize * sw as usize;
        let img = Image { w: sw, h: bottom - top, px: s.px()[from..to].to_vec() };
        let (w, h) = (dib.w, dib.h);
        gfx::copy(dib.px(), w, h, &img, sl.area.left, top);
        // Cut short (a short card): the hairline still closes it.
        if bottom < sl.area.bottom {
            gfx::fill_rect(dib.px(), w, h, 0, bottom - 1, w, 1, t.border);
        }
    }

    /// A small tooltip under `anchor`, right-aligned with it and kept inside the window.
    fn paint_tip(&self, dib: &mut Dib, anchor: RECT, tip: &str) {
        let Some(fonts) = self.fonts.as_ref() else { return };
        let t = self.theme;
        let p = |d: f64| win::scale(d, self.dpi);
        let tw = {
            let _s = text::Select::font(dib.dc, fonts.label.0);
            text::width(dib.dc, tip)
        } + p(20.0);
        let tw = tw.min(dib.w - 2 * p(8.0));
        let left = (anchor.right - tw).clamp(p(8.0), (dib.w - p(8.0) - tw).max(p(8.0)));
        let top = anchor.bottom + p(6.0);
        let rc = RECT { left, top, right: left + tw, bottom: top + p(26.0) };
        let rf = RectF::new(rc.left as f32, rc.top as f32, tw as f32, (rc.bottom - rc.top) as f32);
        let (bw, bh) = (dib.w, dib.h);
        gfx::shadow(dib.px(), bw, bh, rf, p(6.0) as f32, p(2.0) as f32, p(8.0) as f32, 0x000000, if t.dark { 0.35 } else { 0.12 });
        gfx::fill_round_rect(dib.px(), bw, bh, rf, p(6.0) as f32, t.raised, 1.0);
        gfx::stroke_round_rect(dib.px(), bw, bh, rf, p(6.0) as f32, 1.0, t.border, 1.0);
        let inner = RECT { left: rc.left + p(10.0), right: rc.right - p(10.0), ..rc };
        text::draw_line(dib.dc, fonts.label.0, tip, inner, t.text, DT_LEFT | DT_END_ELLIPSIS);
    }

    fn paint_log(&self, dib: &mut Dib, lr: RECT) {
        let (lw, lh) = (lr.right - lr.left, lr.bottom - lr.top);
        let (Some(fonts), Some(mut log)) = (self.fonts.as_ref(), Dib::new(lw, lh)) else { return };
        gfx::clear(log.px(), self.theme.surface);
        if self.log.entries.is_empty() {
            self.paint_empty(&mut log, lw, lh, lr);
        } else {
            self.paint_entries(&mut log, lw, lh);
        }
        // "↓ New messages" over the bottom of the log.
        if let Some(pr) = self.pill_rect() {
            let t = self.theme;
            let r = RECT { left: pr.left - lr.left, top: pr.top - lr.top, right: pr.right - lr.left, bottom: pr.bottom - lr.top };
            let rf = RectF::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
            let hot = self.hover == Some(Hot::NewPill);
            let (bw, bh) = (log.w, log.h);
            gfx::shadow(log.px(), bw, bh, rf, rf.h / 2.0, self.px(2.0) as f32, self.px(8.0) as f32, 0x000000, if t.dark { 0.35 } else { 0.12 });
            gfx::fill_round_rect(log.px(), bw, bh, rf, rf.h / 2.0, if hot { theme::mix(t.raised, t.border, 0.6) } else { t.raised }, 1.0);
            gfx::stroke_round_rect(log.px(), bw, bh, rf, rf.h / 2.0, 1.0, t.border, 1.0);
            text::draw_line(log.dc, fonts.label.0, &format!("↓  {}", i18n::t(Msg::NewMessages)), r, t.text, DT_CENTER);
        }
        let img = Image { w: log.w, h: log.h, px: log.px().to_vec() };
        let (w, h) = (dib.w, dib.h);
        gfx::copy(dib.px(), w, h, &img, lr.left, lr.top);
    }
}

/// The mode's name, for the header's switch.
fn mode_msg(m: crate::Mode) -> Msg {
    match m {
        crate::Mode::AskFirst => Msg::ModeAsk,
        crate::Mode::Background => Msg::ModeBackground,
        crate::Mode::Drive => Msg::ModeDrive,
        crate::Mode::Guide => Msg::ModeGuide,
    }
}

/// Amber, for "paused".
const AMBER: u32 = 0xF2A93B;

/// Foxy's head at `(cx, cy)` with radius `r`, and the ring that says what he is doing: listening rings that
/// follow the voice, a shimmer while he thinks, a dot circling while he works, a soft pulse while he waits for
/// your OK, still amber when paused, a little landing hop when done, one shake when something failed.
#[allow(clippy::too_many_arguments)]
fn paint_state(px: &mut [u32], w: i32, h: i32, head: Option<&Image>, a: Activity, since: Duration, level: f32, (cx, cy, r): (f32, f32, f32), t: &Theme, dpi: u32) {
    use std::f32::consts::{PI, TAU};
    let p = |d: f64| win::scale(d, dpi) as f32;
    let ms = since.as_millis() as f32;
    let (mut dx, mut dy) = (0.0f32, 0.0f32);
    match a {
        Activity::Idle => gfx::stroke_circle(px, w, h, cx, cy, r + p(1.5), 1.0, t.border, 1.0),
        Activity::Listening => {
            gfx::fill_circle(px, w, h, cx, cy, r + p(2.0) + p(5.0) * level, ACCENT, 0.22);
            let k = (ms % 1400.0) / 1400.0;
            gfx::stroke_circle(px, w, h, cx, cy, r + p(2.0) + p(6.0) * k, p(1.5), ACCENT, 0.7 * (1.0 - k));
            gfx::stroke_circle(px, w, h, cx, cy, r + p(1.5), p(1.5), ACCENT, 1.0);
        }
        Activity::Thinking | Activity::Transcribing => {
            // A comet of dots going round: brightest at its head.
            let turn = (ms % 1200.0) / 1200.0;
            for i in 0..12 {
                let f = i as f32 / 12.0;
                let ang = (f + turn) * TAU;
                let tail = (1.0 - f).powi(2);
                gfx::fill_circle(px, w, h, cx + (r + p(3.0)) * ang.cos(), cy + (r + p(3.0)) * ang.sin(), p(1.3), ACCENT, 0.15 + 0.85 * tail);
            }
        }
        Activity::Acting => {
            gfx::stroke_circle(px, w, h, cx, cy, r + p(2.5), 1.0, ACCENT, 0.35);
            let ang = (ms % 1100.0) / 1100.0 * TAU - PI / 2.0;
            gfx::fill_circle(px, w, h, cx + (r + p(2.5)) * ang.cos(), cy + (r + p(2.5)) * ang.sin(), p(2.3), ACCENT, 1.0);
        }
        Activity::Waiting => {
            let k = 0.5 + 0.5 * (ms / 700.0 * PI).sin();
            gfx::fill_circle(px, w, h, cx, cy, r + p(2.0) + p(3.0) * k, ACCENT, 0.18);
            gfx::stroke_circle(px, w, h, cx, cy, r + p(2.0), p(2.0), ACCENT, 0.45 + 0.45 * k);
        }
        Activity::Paused => gfx::stroke_circle(px, w, h, cx, cy, r + p(2.0), p(2.0), AMBER, 0.95),
        Activity::Done => {
            let k = (ms / 700.0).min(1.0);
            if k < 1.0 {
                gfx::stroke_circle(px, w, h, cx, cy, r + p(2.0) + p(9.0) * k, p(1.5), ACCENT, 1.0 - k);
            }
            gfx::stroke_circle(px, w, h, cx, cy, r + p(2.0), p(2.0), ACCENT, 1.0);
            if ms < 500.0 {
                dy = -((ms / 500.0 * PI * 2.0).sin()).abs() * r * 0.18 * (1.0 - ms / 500.0);
            }
        }
        Activity::Error => {
            gfx::stroke_circle(px, w, h, cx, cy, r + p(2.0), p(2.0), DANGER, 1.0);
            if ms < 450.0 {
                dx = (ms / 450.0 * PI * 6.0).sin() * r * 0.2 * (1.0 - ms / 450.0);
            }
        }
    }
    if let Some(img) = head {
        gfx::blit(px, w, h, img, (cx - img.w as f32 / 2.0 + dx).round() as i32, (cy - img.h as f32 / 2.0 + dy).round() as i32, 256);
    }
}

/// The full chat's size as the user left it, in DIP ("w,h").
fn saved_size() -> Option<(i32, i32)> {
    parse_offset(&win::state_get("ChatSize")?).filter(|&(w, h)| w > 0 && h > 0)
}

fn save_size((w, h): (i32, i32)) {
    win::state_set("ChatSize", &format!("{w},{h}"));
}

/// Where the chat history is kept: `FOXY_CHAT_HISTORY` (a file, or "off"), else
/// `%LOCALAPPDATA%\\Foxy\\chat-history.txt`.
fn history_path() -> Option<std::path::PathBuf> {
    match std::env::var("FOXY_CHAT_HISTORY") {
        Ok(v) if v.trim().eq_ignore_ascii_case("off") => None,
        Ok(v) if !v.trim().is_empty() => Some(v.trim().into()),
        _ => std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join(r"Foxy\chat-history.txt")),
    }
}

/// Bring back the last conversation (once, at start).
fn load_history() {
    let Some(text) = history_path().and_then(|p| std::fs::read_to_string(p).ok()) else { return };
    let lines = chatlog::load_history(&text);
    with(|p| {
        for (at, l) in lines.iter().rev().take(HISTORY_LINES).rev() {
            p.log.push_at(l, MAX_ENTRIES, *at);
        }
        p.log_ver += 1;
    });
}

/// Write the history now, on a background thread (the UI never waits on the disk). Keys are never written
/// ([`chatlog::save_history`]).
fn save_history() {
    let Some(path) = history_path() else { return };
    let Some(text) = with(|p| {
        let keep: std::collections::VecDeque<(u64, String)> = p.log.lines.iter().rev().take(HISTORY_LINES).rev().cloned().collect();
        chatlog::save_history(&keep)
    }) else {
        return;
    };
    let _ = std::thread::Builder::new().name("foxy-chat-save".into()).spawn(move || {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written beside, then moved over the old file, so a crash never leaves half a history.
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    });
}

/// "New chat": clear the conversation here and tell the app to forget it.
fn new_chat() {
    with(|p| {
        p.log.clear();
        p.log_ver += 1;
        p.sel = None;
        p.scroll = 0;
        p.unseen = false;
        p.outcome = None;
        p.invalidate();
    });
    save_history();
    ui::emit(FaceEvent::NewChat);
}

/// The mode menu under the header's switch.
fn mode_menu() {
        let Some((hwnd, rc, current)) = with(|p| (p.hwnd, p.rects.mode, p.mode)) else { return };
    let Some(rc) = rc else { return };
    let items = [
        (crate::Mode::AskFirst, Msg::ModeAsk, Msg::ModeAskWhy),
        (crate::Mode::Background, Msg::ModeBackground, Msg::ModeBackgroundWhy),
        (crate::Mode::Drive, Msg::ModeDrive, Msg::ModeDriveWhy),
        (crate::Mode::Guide, Msg::ModeGuide, Msg::ModeGuideWhy),
    ];
    let entries = items.iter().enumerate().map(|(i, (m, name, why))| crate::menu::Item::new(i + 1, t(*name)).detail(t(*why)).checked(*m == current)).collect();
    let (mut a, mut b) = (POINT { x: rc.left, y: rc.top }, POINT { x: rc.right, y: rc.bottom });
    // SAFETY: plain coordinate conversions for our own window.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut a);
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut b);
    }
    let under = RECT { left: a.x, top: a.y, right: b.x, bottom: b.y };
    let chosen = crate::menu::show(Some(hwnd), crate::menu::Place::Below(under), entries).unwrap_or(0);
    if let Some((m, _, _)) = chosen.checked_sub(1).and_then(|i| items.get(i)) {
        set_mode(*m);
        ui::emit(FaceEvent::SetMode(*m));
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

/// The client point a mouse message carries (signed: with the capture it can lie left of or above the window).
fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

fn key_down(vk: u16) -> bool {
    // SAFETY: plain key-state query.
    unsafe { GetKeyState(vk as i32) < 0 }
}

/// Ctrl without Alt: AltGr (Ctrl+Alt on AZERTY and other layouts) types characters and is no shortcut.
fn ctrl_only() -> bool {
    key_down(VK_CONTROL.0) && !key_down(VK_MENU.0)
}

/// Delete the word before the caret (Ctrl+Backspace), which a plain EDIT does not do.
fn delete_word(edit: HWND) {
    let text: Vec<u16> = win::utf16(&edit_text(edit));
    let (start, end) = edit_sel(edit);
    let from = if start != end {
        start as usize
    } else {
        // Word boundaries are found on characters; the EDIT counts UTF-16 units.
        let units = &text[..(start as usize).min(text.len())];
        let chars: Vec<char> = char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or('\u{FFFD}')).collect();
        let k = chatlog::word_start_before(&chars, chars.len());
        chars[..k].iter().map(|c| c.len_utf16()).sum()
    };
    let empty = [0u16];
    // SAFETY: selection then replace with an empty string (undoable).
    unsafe {
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(from)), Some(LPARAM(end as isize)));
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
            // The control strip by keyboard: Tab from an empty input goes along its buttons (Shift+Tab back), Enter
            // or Space presses the one with the ring, Esc or any other key returns to the input.
            let focus = with(|p| p.strip_focused()).flatten();
            if vk == VK_TAB.0 && (focus.is_some() || edit_text(hwnd).trim().is_empty()) {
                let back = key_down(VK_SHIFT.0);
                if with(|p| p.strip_tab(back)).unwrap_or(false) || focus.is_some() {
                    return LRESULT(0);
                }
            }
            if let Some(hot) = focus {
                with(|p| {
                    p.strip_focus = None;
                    p.swallow_space = vk == VK_SPACE.0;
                    p.invalidate();
                });
                if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                    match hot {
                        Hot::Resume => ui::emit(FaceEvent::Resume),
                        Hot::DoNow(i) => ui::emit(FaceEvent::DoNow(i)),
                        Hot::Unqueue(i) => ui::emit(FaceEvent::Unqueue(i)),
                        _ => {}
                    }
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 {
                    return LRESULT(0);
                }
            }
            if vk == VK_RETURN.0 {
                if key_down(VK_SHIFT.0) {
                    // Shift+Enter: a new line in the request.
                    let nl = win::wide("\r\n");
                    // SAFETY: our own EDIT; nl is null-terminated.
                    unsafe { SendMessageW(hwnd, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(nl.as_ptr() as isize))) };
                } else {
                    submit();
                }
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                escape();
                return LRESULT(0);
            }
            // Tab while a task runs: line the request up for after it (Enter tells the task).
            if vk == 0x09 && !key_down(VK_SHIFT.0) && queue_input(hwnd) {
                return LRESULT(0);
            }
            if vk == VK_UP.0 && ctrl_only() {
                with(|p| p.toggle_card());
                return LRESULT(0);
            }
            if (vk == VK_UP.0 || vk == VK_DOWN.0) && !key_down(VK_SHIFT.0) {
                let empty = edit_text(hwnd).trim().is_empty();
                let browsing = with(|p| p.recall.is_some()).unwrap_or(false);
                // SAFETY: plain queries on our own EDIT (-1: the caret's line).
                let (line, lines) = unsafe {
                    (
                        SendMessageW(hwnd, EM_LINEFROMCHAR, Some(WPARAM(usize::MAX)), None).0 as i32,
                        SendMessageW(hwnd, EM_GETLINECOUNT, None, None).0 as i32,
                    )
                };
                if browses_history(vk == VK_UP.0, empty, browsing, line, lines) {
                    recall(vk == VK_UP.0);
                    return LRESULT(0);
                }
            }
            if vk == b'A' as u16 && ctrl_only() {
                let log = with(|p| {
                    if p.log_focus && p.card && !p.log.entries.is_empty() {
                        p.select_all();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if !log {
                    // SAFETY: select all in our own EDIT.
                    unsafe { SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))) };
                }
                return LRESULT(0);
            }
            if vk == VK_BACK.0 && ctrl_only() {
                delete_word(hwnd);
                return LRESULT(0);
            }
        }
        // Ctrl+C: the input's own selection if it has one, else the conversation's.
        WM_CHAR if wp.0 == 0x03 => {
            let (s, e) = edit_sel(hwnd);
            if s == e {
                let text = with(|p| p.selected_text()).unwrap_or_default();
                if !text.is_empty() {
                    copy_to_clipboard(&text);
                    return LRESULT(0);
                }
            }
        }
        // The Space that pressed a strip button.
        WM_CHAR if wp.0 == 0x20 && with(|p| std::mem::take(&mut p.swallow_space)).unwrap_or(false) => return LRESULT(0),
        // The keyboard left the chat: no ring stays behind.
        WM_KILLFOCUS => {
            with(|p| {
                if p.strip_focus.take().is_some() {
                    p.invalidate();
                }
            });
        }
        // Enter, Esc, Tab, Ctrl+A and Ctrl+Backspace would beep or insert junk.
        WM_CHAR if matches!(wp.0, 0x0D | 0x0A | 0x1B | 0x09 | 0x01 | 0x7F) => return LRESULT(0),
        WM_CHAR => {
            // Typing goes back to the input: Ctrl+A and Ctrl+C act on it again.
            with(|p| p.log_focus = false);
        }
        WM_LBUTTONDOWN => {
            with(|p| {
                p.log_focus = false;
                p.strip_focus = None;
            });
        }
        // The wheel scrolls the conversation, unless the input itself has more lines than it shows and the
        // pointer is over it.
        WM_MOUSEWHEEL => {
            // SAFETY: plain query on our own EDIT.
            let overflow = unsafe { SendMessageW(hwnd, EM_GETLINECOUNT, None, None).0 as i32 } > MAX_INPUT_LINES;
            let (popup, _) = hwnds();
            if !overflow {
                // SAFETY: forwarding to our popup window.
                return unsafe { SendMessageW(popup, msg, Some(wp), Some(lp)) };
            }
        }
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
    let (font, muted) = CUE_STYLE.with(Cell::get);
    if font == 0 {
        return;
    }
    let mut rc = RECT::default();
    // SAFETY: a short-lived DC on our own EDIT, released at the end.
    unsafe {
        let _ = GetClientRect(edit, &mut rc);
        // The first line only.
        let lh = {
            let dc = GetDC(Some(edit));
            let _s = text::Select::font(dc, windows::Win32::Graphics::Gdi::HFONT(font as *mut _));
            let h = text::line_height(dc);
            drop(_s);
            ReleaseDC(Some(edit), dc);
            h
        };
        rc.bottom = rc.top + lh;
        let dc = GetDC(Some(edit));
        SetBkMode(dc, TRANSPARENT);
        let live = LIVE_CUE.with(|c| c.borrow().clone());
        let cue = if live.is_empty() { t(Msg::ChatCue) } else { live.as_str() };
        text::draw_line(dc, windows::Win32::Graphics::Gdi::HFONT(font as *mut _), cue, rc, muted, DT_LEFT | DT_END_ELLIPSIS);
        ReleaseDC(Some(edit), dc);
    }
}

/// The right-click menu over the conversation: Copy (the selection), Copy message (the one under the pointer),
/// Copy link (if over one), Copy all. Runs its own message loop, so it is only called with the state free.
fn context_menu(x: i32, y: i32) {
    let info = with(|p| {
        p.ensure_layout();
        let (cx, cy) = p.to_content(x, y)?;
        let target = p.cached().and_then(|l| l.item_at(cy)).map(|it| it.id);
        Some((p.hwnd, !p.selected_text().is_empty(), target, p.link_at(cx, cy), !p.log.entries.is_empty()))
    })
    .flatten();
    let Some((hwnd, has_sel, target, link, any)) = info else { return };
    const C_COPY: usize = 1;
    const C_MESSAGE: usize = 2;
    const C_ALL: usize = 3;
    const C_LINK: usize = 4;
    use crate::menu::Item;
    let mut entries = vec![
        Item::new(C_COPY, t(Msg::Copy)).hint("Ctrl+C").enabled(has_sel),
        Item::new(C_MESSAGE, t(Msg::CopyMessage)).enabled(target.is_some()),
    ];
    if link.is_some() {
        entries.push(Item::new(C_LINK, t(Msg::CopyLink)));
    }
    entries.push(Item::Separator);
    entries.push(Item::new(C_ALL, t(Msg::CopyAll)).enabled(any));
    let at = win::cursor_pos();
    let cmd = crate::menu::show(Some(hwnd), crate::menu::Place::At(POINT { x: at.0, y: at.1 }), entries).unwrap_or(0);
    let text = with(|p| match cmd {
        C_COPY => p.selected_text(),
        C_MESSAGE => target.and_then(|id| p.log.message(id)).map(|s| p.log.copy_text(s)).unwrap_or_default(),
        C_ALL => p.log.all().map(|s| p.log.copy_text(s)).unwrap_or_default(),
        C_LINK => link.clone().unwrap_or_default(),
        _ => String::new(),
    })
    .unwrap_or_default();
    copy_to_clipboard(&text);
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
            let started = Instant::now();
            let done = with(|p| {
                let ok = p.paint(dc, ps.rcPaint);
                // The frame's full area: a chat open shows as one large frame.
                crate::perf::frame(if p.card { "chat" } else { "bar" }, started);
                p.chips = CHIPS.with(|c| c.borrow().clone());
                ok
            })
            .unwrap_or(false);
            // SAFETY: matches BeginPaint.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            guard::report_paint(hwnd, done);
            LRESULT(0)
        }
        WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => {
            with(|p| {
                let text = edit_text(p.edit);
                let has = text.chars().any(|c| !c.is_whitespace());
                if text.is_empty() {
                    p.recall = None;
                }
                if has != p.has_text {
                    p.has_text = has;
                    p.invalidate();
                }
                // SAFETY: plain query on our own EDIT.
                let lines = unsafe { SendMessageW(p.edit, EM_GETLINECOUNT, None, None).0 as i32 }.clamp(1, MAX_INPUT_LINES);
                if lines != p.input_lines {
                    p.input_lines = lines;
                    p.input_resized();
                }
            });
            if CUE_MANUAL.with(Cell::get) {
                let (_, edit) = hwnds();
                // SAFETY: repaint the input so the cue text appears/disappears cleanly.
                unsafe {
                    let _ = InvalidateRect(Some(edit), None, true);
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                if crate::menu::is_menu(HWND(lp.0 as *mut _)) {
                    // Our own menu (the mode switch, right-click) took the keyboard for a moment.
                    return LRESULT(0);
                }
                // The quick bar closes when the user clicks elsewhere; the full chat stays until closed. (If the
                // state is busy now, the watchdog closes it a moment later.)
                let keep = with(|p| p.mic != Mic::Off || p.card).unwrap_or(true);
                if !keep {
                    auto_hide();
                }
            } else {
                // However the chat was activated (a click on its frame or the conversation, Alt+Tab, the
                // hotkey), the keyboard goes to the input, or to Settings while that shows. (Clicks inside the
                // page focus what they hit there.)
                let page = with(|p| {
                    p.was_active = true;
                    p.page_settings
                });
                match page {
                    Some(true) => crate::settings::focus_page(),
                    _ => {
                        let (_, edit) = hwnds();
                        // SAFETY: focus our own child.
                        let _ = unsafe { SetFocus(Some(edit)) };
                    }
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if with(|p| p.page_settings).unwrap_or(false) {
                crate::settings::focus_page();
            } else {
                let (_, edit) = hwnds();
                // SAFETY: focus our own child.
                let _ = unsafe { SetFocus(Some(edit)) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_point(lp);
            with(|p| {
                if !p.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    // SAFETY: tme is fully initialised for our own window.
                    p.tracking_leave = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
                }
                if p.drag.is_some() {
                    p.log_drag(x, y);
                    return;
                }
                if p.card {
                    p.ensure_layout();
                }
                let h = p.hit(x, y);
                let item = p.to_content(x, y).and_then(|(_, cy)| p.cached().and_then(|l| l.item_at(cy)).map(|it| it.id));
                if h != p.hover {
                    p.hover_at = Instant::now();
                    p.tip_up = false;
                }
                if h != p.hover || item != p.hover_item {
                    p.hover = h;
                    p.hover_item = item;
                    p.invalidate();
                }
            });
            // A strip button's tooltip comes after a moment.
            if with(|p| p.tip_text().is_some() && !p.tip_up).unwrap_or(false) {
                ui::wake();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|p| {
                p.tracking_leave = false;
                if p.hover.is_some() || p.hover_item.is_some() {
                    p.hover = None;
                    p.hover_item = None;
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_point(lp);
            let shift = key_down(VK_SHIFT.0);
            with(|p| {
                p.pressed = p.hit(x, y);
                p.strip_focus = None;
                if p.pressed.is_none() && p.card && p.to_content(x, y).is_some() && !p.log.entries.is_empty() {
                    p.log_down(x, y, shift);
                } else if p.pressed.is_none() {
                    p.log_focus = false;
                }
                p.invalidate();
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_point(lp);
            let (clicked, link) = with(|p| {
                let mut link = None;
                if p.drag.is_some() {
                    p.end_drag();
                    link = p.pending_link.take();
                    if p.sel.is_some_and(|s| s.is_empty()) {
                        p.sel = None;
                    }
                }
                let h = p.hit(x, y);
                let pr = p.pressed.take();
                p.invalidate();
                (if h == pr { h } else { None }, link)
            })
            .unwrap_or((None, None));
            if let Some(url) = link {
                win::open_url(&url);
            }
            match clicked {
                Some(Hot::Send) if with(|p| p.busy && p.card && !p.has_text).unwrap_or(false) => ui::emit(FaceEvent::StopRequested),
                Some(Hot::Send) => submit(),
                Some(Hot::NewChat) => new_chat(),
                Some(Hot::Mode) => mode_menu(),
                Some(Hot::Retry(id)) => {
                    let text = with(|p| p.log.get(id).map(|e| e.text.clone())).flatten();
                    if let Some(text) = text {
                        ui::emit(FaceEvent::Submit(text));
                    }
                }
                Some(Hot::Edit(id)) => {
                    let text = with(|p| p.log.get(id).map(|e| e.text.clone())).flatten();
                    if let Some(text) = text {
                        let (_, edit) = hwnds();
                        let w = win::wide(&text.replace('\n', "\r\n"));
                        // SAFETY: our own EDIT; caret to the end.
                        unsafe {
                            let _ = SetWindowTextW(edit, PCWSTR(w.as_ptr()));
                            let n = w.len().saturating_sub(1);
                            SendMessageW(edit, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
                            let _ = SetFocus(Some(edit));
                        }
                    }
                }
                Some(Hot::Mic) => mic_click(),
                Some(Hot::Stop) => ui::emit(FaceEvent::StopRequested),
                Some(Hot::Resume) => ui::emit(FaceEvent::Resume),
                Some(Hot::DoNow(i)) => ui::emit(FaceEvent::DoNow(i)),
                Some(Hot::Queued(_)) => {}
                Some(Hot::Unqueue(i)) => ui::emit(FaceEvent::Unqueue(i)),
                Some(Hot::Settings) => ui::emit(FaceEvent::OpenSettings),
                Some(Hot::Close) => hide(true),
                Some(Hot::Suggestion(i)) => {
                    set_input(t(SUGGESTIONS[i]));
                    submit();
                }
                Some(Hot::Copy(id)) => {
                    let text = with(|p| p.log.message(id).map(|s| p.log.copy_text(s)).unwrap_or_default()).unwrap_or_default();
                    if copy_to_clipboard(&text) {
                        with(|p| {
                            p.copied = Some((id, Instant::now()));
                            p.invalidate();
                        });
                        ui::wake();
                    }
                }
                Some(Hot::NewPill) => {
                    with(|p| {
                        p.scroll = 0;
                        p.unseen = false;
                        p.invalidate();
                    });
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with(|p| {
                if p.drag.is_some() && lp.0 != hwnd.0 as isize {
                    p.drag = None;
                    // SAFETY: our own timer.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DRAG);
                    }
                }
            });
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = lparam_point(lp);
            let in_log = with(|p| p.card && p.to_content(x, y).is_some() && !p.log.entries.is_empty()).unwrap_or(false);
            if in_log {
                context_menu(x, y);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_GHOST => {
            with(|p| p.update_click_through());
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_SAVE => {
            // SAFETY: our own timer (one shot).
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SAVE);
            }
            save_history();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_DRAG => {
            with(|p| p.drag_scroll());
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (x, y) = client_cursor(hwnd);
            #[derive(PartialEq)]
            enum C {
                Hand,
                Beam,
                Arrow,
                Default,
            }
            let c = with(|p| {
                // A queued request's row is not a button itself (its Do now and ✕ are).
                if p.hit(x, y).is_some_and(|h| !matches!(h, Hot::Queued(_))) {
                    return C::Hand;
                }
                if p.drag.is_some() {
                    return C::Beam;
                }
                if let Some((cx, cy)) = p.to_content(x, y).filter(|_| p.card) {
                    if p.link_at(cx, cy).is_some() {
                        return C::Hand;
                    }
                    if p.cached().and_then(|l| l.over_text(cx, cy)).is_some() {
                        return C::Beam;
                    }
                }
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT { C::Arrow } else { C::Default }
            })
            .unwrap_or(C::Default);
            let id = match c {
                C::Hand => IDC_HAND,
                C::Beam => IDC_IBEAM,
                C::Arrow => IDC_ARROW,
                // SAFETY: default handling (the EDIT sets its own I-beam).
                C::Default => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            };
            // SAFETY: stock cursor.
            unsafe {
                if let Ok(cur) = LoadCursorW(None, id) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with(|p| {
                if p.card {
                    p.ensure_layout();
                    p.scroll = (p.scroll + delta * p.px(48.0) / 120).clamp(0, p.scroll_max.get());
                    if p.scroll == 0 {
                        p.unseen = false;
                    }
                    if p.drag.is_some() {
                        let (x, y) = client_cursor(p.hwnd);
                        p.log_drag(x, y);
                    }
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xFFFF) as u32;
            // SAFETY: for WM_DPICHANGED, lParam points to the suggested window RECT.
            let suggested = unsafe { *(lp.0 as *const RECT) };
            with(|p| {
                if dpi != p.dpi {
                    p.apply_dpi(dpi);
                    let (w, h) = p.size();
                    p.layout_for(w, h);
                    let mon = Monitor::of_point(suggested.left + w / 2, suggested.top + h / 2);
                    p.mon = Some(mon);
                    // Where Windows suggests, at our own size for that DPI, kept inside the monitor's work area.
                    let wa = mon.work;
                    let x = suggested.left.clamp(wa.x, (wa.x + wa.w - w).max(wa.x));
                    let y = suggested.top.clamp(wa.y, (wa.y + wa.h - h).max(wa.y));
                    // SAFETY: our own window.
                    unsafe {
                        let _ = SetWindowPos(p.hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
                    }
                    p.invalidate();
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
            // Where the hit test asks about (not where the mouse happens to be).
            let (x, y) = {
                let (sx, sy) = lparam_point(lp);
                let mut pt = POINT { x: sx, y: sy };
                // SAFETY: valid in/out pointer, our own window.
                let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                (pt.x, pt.y)
            };
            let edge = with(|p| {
                if !p.card {
                    return None;
                }
                let (w, h) = (p.rects.w, p.rects.h);
                resize_edge(x, y, w, h, p.px(RESIZE_BORDER))
            })
            .flatten();
            if let Some(ht) = edge {
                return LRESULT(ht as isize);
            }
            if with(|p| p.page_settings || p.draggable(x, y)).unwrap_or(false) { LRESULT(HTCAPTION as isize) } else { def }
        }
        WM_GETMINMAXINFO => {
            let min = with(|p| p.card.then(|| (p.px(CARD_MIN.0), p.px(CARD_MIN.1)))).flatten();
            if let Some((w, h)) = min {
                // SAFETY: for WM_GETMINMAXINFO, lParam points to a MINMAXINFO we may change.
                let mm = unsafe { &mut *(lp.0 as *mut windows::Win32::UI::WindowsAndMessaging::MINMAXINFO) };
                mm.ptMinTrackSize = POINT { x: w, y: h };
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let (w, h) = ((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
            // While the user drags an edge the conversation and the input reflow live. (Sizes set by `place` come
            // here while the state is borrowed: it lays itself out.)
            let page = with(|p| {
                if p.visible && (p.rects.w != w || p.rects.h != h) {
                    p.layout_for(w, h);
                    p.invalidate();
                }
                p.page_settings
            })
            .unwrap_or(false);
            if page {
                crate::settings::fit_page(w, h);
            }
            LRESULT(0)
        }
        // A popup has nothing to maximize or a system menu to show.
        WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP => LRESULT(0),
        WM_EXITSIZEMOVE => {
            with(|p| {
                let mut rc = RECT::default();
                // SAFETY: valid out-pointer, our own window.
                let _ = unsafe { GetWindowRect(p.hwnd, &mut rc) };
                let mon = Monitor::of_point(rc.left + (rc.right - rc.left) / 2, rc.top + (rc.bottom - rc.top) / 2);
                p.mon = Some(mon);
                save_offset(p.card, (rc.left - mon.work.x, rc.top - mon.work.y));
                if p.card {
                    // In DIP, so it comes back the same size on a monitor with another scale.
                    let dip = |v: i32| (f64::from(v) * 96.0 / f64::from(p.dpi.max(1))).round() as i32;
                    save_size((dip(rc.right - rc.left), dip(rc.bottom - rc.top)));
                }
            });
            LRESULT(0)
        }
        WM_POPUP_RETRY => {
            match wp.0 {
                RETRY_HIDE => hide(false),
                RETRY_HIDE_RESTORE => hide(true),
                3 => open(lp.0 != 0, false),
                4 => open(lp.0 != 0, true),
                _ => {}
            }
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
    fn the_chat_never_covers_what_foxy_works_on() {
        let chat = RECT { left: 100, top: 100, right: 500, bottom: 700 };
        assert!(covers(chat, foxy_core::Rect::new(450, 650, 120, 30)), "a corner under it");
        assert!(!covers(chat, foxy_core::Rect::new(500, 100, 50, 50)), "just beside it");
        assert!(!covers(chat, foxy_core::Rect::new(10, 10, 90, 90)));
    }

    #[test]
    fn long_model_calls_show_their_time_and_never_look_stuck() {
        assert_eq!(elapsed_note("thinking", 2), None, "nothing before 3 s");
        assert_eq!(elapsed_note("reasoning", 7).as_deref(), Some("· 7 s"));
        assert_eq!(elapsed_note("acting", 30), None, "only model phases count time");
        assert_eq!(gentle_line("thinking", 14, "Asking the AI…".into()), "Asking the AI…");
        assert_eq!(gentle_line("thinking", 16, "Asking the AI…".into()), t(Msg::StatusStillWorking));
        assert_eq!(gentle_line("reasoning", 40, "Thinking: compare".into()), "Thinking: compare", "thoughts stay");
        let mut l = StatusLine::default();
        l.set(Some("Asking the AI…".into()), "thinking");
        assert!(l.slide && l.prev.is_none());
        l.set(Some("Thinking: a".into()), "reasoning");
        assert!(l.slide, "a new phase slides");
        l.set(Some("Thinking: b".into()), "reasoning");
        assert!(!l.slide, "the next thought crossfades in place");
        assert_eq!(l.prev.as_deref(), Some("Thinking: a"));
        let at = l.changed;
        l.set(Some("Thinking: b".into()), "reasoning");
        assert_eq!(l.changed, at, "the same line is no change");
    }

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
    fn esc_never_stops_a_task_from_the_quick_bar() {
        use EscAction::*;
        assert_eq!(esc_action(true, true, true, true), CancelTake, "a take goes first");
        assert_eq!(esc_action(false, true, true, true), ClearSelection);
        assert_eq!(esc_action(false, false, true, true), Stop, "the full chat says 'Esc to stop'");
        assert_eq!(esc_action(false, false, false, true), Close, "the quick bar only closes");
        assert_eq!(esc_action(false, false, true, false), Close);
    }

    #[test]
    fn the_quick_bar_closes_once_the_user_is_elsewhere() {
        // (card, mic, foreground is ours, was active, foreground moved on since it opened)
        assert!(bar_should_close(false, Mic::Off, false, true, false), "lost the foreground");
        assert!(bar_should_close(false, Mic::Off, false, false, true), "never had it, and the user moved on");
        assert!(!bar_should_close(false, Mic::Off, false, false, false), "never had it, user still where it opened");
        assert!(!bar_should_close(false, Mic::Off, true, true, true), "it (or Settings) is in front");
        assert!(!bar_should_close(false, Mic::Listening, false, true, true), "listening keeps it");
        assert!(!bar_should_close(true, Mic::Off, false, true, true), "the full chat stays until closed");
    }

    #[test]
    fn up_recalls_only_from_an_empty_input() {
        assert!(browses_history(true, true, false, 0, 1), "Up in an empty input: the last request");
        assert!(!browses_history(true, false, false, 0, 1), "a draft is never replaced");
        assert!(browses_history(true, false, true, 0, 1), "already browsing: older");
        assert!(!browses_history(true, false, true, 1, 3), "Up on a lower line moves the caret");
        assert!(browses_history(false, false, true, 2, 3), "Down from the last line: newer");
        assert!(!browses_history(false, true, false, 0, 1), "Down never starts browsing");
        assert!(!browses_history(false, false, true, 0, 3), "Down on an upper line moves the caret");
    }

    #[test]
    fn the_chat_size_is_clamped_to_its_minimum_and_the_work_area() {
        // Nothing saved: the default size, scaled for the monitor.
        assert_eq!(card_size(None, 96, (1920, 1040)), (win::scale(CARD.0, 96), win::scale(CARD.1, 96)));
        // A saved size in DIP doubles at 200%.
        assert_eq!(card_size(Some((500, 700)), 192, (3840, 2080)), (1000, 1400));
        // Never smaller than the minimum…
        assert_eq!(card_size(Some((10, 10)), 96, (1920, 1040)), (CARD_MIN.0 as i32, CARD_MIN.1 as i32));
        // …nor larger than the work area (even when that is smaller than the minimum).
        assert_eq!(card_size(Some((5000, 5000)), 96, (1280, 720)), (1280, 720));
        assert_eq!(card_size(Some((500, 700)), 96, (300, 400)), (300, 400));
    }

    #[test]
    fn resize_edges_and_corners() {
        use windows::Win32::UI::WindowsAndMessaging::{HTBOTTOM, HTBOTTOMRIGHT, HTLEFT, HTTOPLEFT, HTTOPRIGHT};
        let (w, h, b) = (400, 600, 6);
        assert_eq!(resize_edge(200, 300, w, h, b), None, "the middle is not an edge");
        assert_eq!(resize_edge(0, 300, w, h, b), Some(HTLEFT));
        assert_eq!(resize_edge(200, 599, w, h, b), Some(HTBOTTOM));
        assert_eq!(resize_edge(2, 2, w, h, b), Some(HTTOPLEFT));
        // Corners are a little bigger than the border, so they are easy to grab.
        assert_eq!(resize_edge(390, 3, w, h, b), Some(HTTOPRIGHT));
        assert_eq!(resize_edge(398, 590, w, h, b), Some(HTBOTTOMRIGHT));
    }

    #[test]
    fn the_task_phase_drives_the_state_fox() {
        use foxy_core::{TaskStatus as S, UserWait};
        assert_eq!(phase(None), None);
        assert_eq!(phase(Some(&S::Thinking { step: 2 })), Some((true, false, Some(S::Thinking { step: 2 }.line()))));
        let r = S::Reasoning { step: 2, thought: "Finding the Save button".into() };
        assert_eq!(phase(Some(&r)), Some((true, false, Some(r.line()))));
        let looking = phase(Some(&S::Looking)).unwrap();
        assert!(looking.0 && looking.2.is_some_and(|l| !l.is_empty()), "looking reads as thinking, with its line");
        assert_eq!(phase(Some(&S::Acting { what: "Clicking \"OK\"".into() })), Some((false, false, Some("Clicking \"OK\"".into()))));
        assert_eq!(phase(Some(&S::WaitingForYou { why: UserWait::Approval })).map(|p| p.1), Some(true));
        assert_eq!(phase(Some(&S::Finished { success: true })), None);
        let retry = phase(Some(&S::Retrying { seconds: 3 })).and_then(|p| p.2).unwrap();
        let a = activity(Mic::Off, true, false, false, true, None);
        assert_eq!(header_status(a, "", 2, "Opening Paint", Some(&retry)).as_deref(), Some(retry.as_str()), "the live line wins");
    }

    #[test]
    fn the_state_icon_reads_the_most_urgent_state() {
        let a = |mic, busy, waiting, paused, thinking, outcome| activity(mic, busy, waiting, paused, thinking, outcome);
        assert_eq!(a(Mic::Off, false, false, false, false, None), Activity::Idle);
        assert_eq!(a(Mic::Listening, true, true, false, false, None), Activity::Listening, "your voice comes first");
        assert_eq!(a(Mic::Off, true, true, false, true, None), Activity::Waiting, "an OK to give beats working");
        assert_eq!(a(Mic::Off, true, false, true, false, None), Activity::Paused);
        assert_eq!(a(Mic::Off, true, false, false, true, None), Activity::Thinking);
        assert_eq!(a(Mic::Off, true, false, false, false, None), Activity::Acting);
        assert_eq!(a(Mic::Off, false, false, false, false, Some(true)), Activity::Done);
        assert_eq!(a(Mic::Off, false, false, false, false, Some(false)), Activity::Error);
    }

    #[test]
    fn the_header_says_something_only_when_it_tells_you_something() {
        assert_eq!(header_status(Activity::Idle, "", 0, "", None), None, "no more \"Ready\"");
        assert_eq!(header_status(Activity::Done, "", 3, "x", None), None);
        assert_eq!(header_status(Activity::Listening, "Listening…", 0, "", None).as_deref(), Some("Listening…"));
        let step = header_status(Activity::Acting, "", 3, "Opening Paint", None).unwrap();
        assert!(step.contains('3') && step.contains("Opening Paint"), "{step}");
        assert!(header_status(Activity::Thinking, "", 0, "", None).is_some());
    }

    #[test]
    fn the_chat_steps_aside_only_while_the_pointer_is_over_it() {
        assert!(steps_aside(true, true, true));
        assert!(!steps_aside(true, true, false), "only when it is over the chat");
        assert!(!steps_aside(false, true, true), "only while Foxy works");
        assert!(!steps_aside(true, false, true));
    }

    fn view(phase: foxy_core::ControlPhase, queued: usize) -> foxy_core::ControlView {
        foxy_core::ControlView {
            phase,
            queue: (0..queued).map(|i| format!("request {i}")).collect(),
            resumable: (phase == foxy_core::ControlPhase::Idle).then(|| "write an email to Sarah".into()),
            goal: (phase != foxy_core::ControlPhase::Idle).then(|| "write an email to Sarah".into()),
        }
    }

    fn within(inner: RECT, outer: RECT) -> bool {
        inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
    }

    fn apart(a: RECT, b: RECT) -> bool {
        a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top
    }

    #[test]
    fn the_strip_reads_the_interruption_state() {
        use foxy_core::ControlPhase as P;
        assert_eq!(strip_state(&view(P::Paused, 0)), Some(StripState::Paused));
        assert_eq!(strip_state(&view(P::TookOver, 0)), Some(StripState::TookOver));
        assert_eq!(strip_state(&view(P::Idle, 0)), Some(StripState::Stopped), "stopped and still resumable");
        assert_eq!(strip_state(&foxy_core::ControlView::default()), None);
        for quiet in [P::Running, P::Holding, P::Awaiting, P::Stopping] {
            assert_eq!(strip_state(&view(quiet, 0)), None, "{quiet:?}");
            assert!(!strip_shows(&view(quiet, 0)));
            assert!(strip_shows(&view(quiet, 1)), "a queue alone shows the strip");
        }
        // A resumed task's own note after its request is not part of what the row says.
        let mut v = view(P::Paused, 0);
        v.goal = Some("open Spotify\n\n(Continue this request where it stopped.)".into());
        assert_eq!(strip_goal(&v, StripState::Paused).as_deref(), Some("open Spotify"));
        assert_eq!(strip_goal(&view(P::Idle, 0), StripState::Stopped).as_deref(), Some("write an email to Sarah"));
    }

    #[test]
    fn the_strip_takes_its_own_room_and_keeps_everything_inside_it() {
        for dpi in [96u32, 144] {
            let p = |d: f64| win::scale(d, dpi);
            let m = StripMetrics::new(dpi, p(52.0), p(44.0));
            let (w, top) = (p(420.0), p(52.0));
            assert_eq!(strip_layout(0, top, w, None, 0, &m).area.bottom, top, "nothing to show: no room taken");
            for state in [None, Some(StripState::Paused), Some(StripState::TookOver), Some(StripState::Stopped)] {
                for queued in 0..=6 {
                    if state.is_none() && queued == 0 {
                        continue;
                    }
                    let l = strip_layout(0, top, w, state, queued, &m);
                    let a = l.area;
                    assert_eq!((a.left, a.top, a.right), (0, top, w));
                    // The log starts at the strip's bottom; everything drawn sits above the divider (its last row).
                    let body = RECT { bottom: a.bottom - 1, ..a };
                    let mut all: Vec<RECT> = Vec::new();
                    if let Some(s) = l.state {
                        assert!(s.text.right <= s.button.left && s.icon.right <= s.text.left, "{dpi} {state:?}");
                        all.extend([s.icon, s.text, s.button]);
                    }
                    all.extend(l.caption);
                    for r in &l.rows {
                        assert!(within(r.badge, r.row) && within(r.do_now, r.row) && within(r.remove, r.row) && within(r.text, r.row));
                        assert!(r.text_hover.right <= r.do_now.left && apart(r.do_now, r.remove), "the words never run under the buttons");
                        assert!(r.badge.right <= r.text.left);
                        all.extend([r.row, r.badge, r.text, r.do_now, r.remove]);
                    }
                    all.extend(l.more.map(|(m, _)| m));
                    for r in &all {
                        assert!(within(*r, body), "{dpi} {state:?} {queued}: {r:?} outside {body:?}");
                    }
                    // At most three rows, then "+N more".
                    assert_eq!(l.rows.len(), queued.min(STRIP_ROWS));
                    assert_eq!(l.more.map(|(_, n)| n), (queued > STRIP_ROWS).then(|| queued - STRIP_ROWS));
                    assert_eq!(l.caption.is_some(), queued > 0);
                    for pair in l.rows.windows(2) {
                        assert!(apart(pair[0].row, pair[1].row), "rows never overlap");
                    }
                    if let (Some(s), Some(c)) = (l.state, l.caption) {
                        assert!(apart(s.button, c), "the state row stays above \"Up next\"");
                    }
                }
            }
        }
        // 150 % is 1.5 times 100 % (within rounding).
        let one = strip_layout(0, 52, 420, Some(StripState::Paused), 5, &StripMetrics::new(96, 52, 44));
        let big = strip_layout(0, 78, 630, Some(StripState::Paused), 5, &StripMetrics::new(144, 78, 66));
        let (h1, h2) = (one.area.bottom - one.area.top, big.area.bottom - big.area.top);
        assert!((h2 - h1 * 3 / 2).abs() <= 3, "{h1} → {h2}");
    }

    #[test]
    fn strip_clicks_land_on_what_is_drawn() {
        let m = StripMetrics::new(96, 52, 44);
        let l = strip_layout(0, 52, 420, Some(StripState::Paused), 2, &m);
        let mid = |r: RECT| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let s = l.state.unwrap();
        assert_eq!(l.hit(mid(s.button).0, mid(s.button).1), Some(Hot::Resume));
        assert_eq!(l.hit(mid(s.text).0, mid(s.text).1), None, "the words are not a button");
        for (i, r) in l.rows.iter().enumerate() {
            assert_eq!(l.hit(mid(r.remove).0, mid(r.remove).1), Some(Hot::Unqueue(i)));
            assert_eq!(l.hit(mid(r.do_now).0, mid(r.do_now).1), Some(Hot::DoNow(i)));
            assert_eq!(l.hit(mid(r.text_hover).0, mid(r.text_hover).1), Some(Hot::Queued(i)));
            // Edges: the first pixel inside belongs to the button, the one just outside does not.
            assert_eq!(l.hit(r.remove.left, r.remove.top), Some(Hot::Unqueue(i)));
            assert_ne!(l.hit(r.remove.left - 1, mid(r.remove).1), Some(Hot::Unqueue(i)));
        }
        assert_eq!(l.hit(5, l.area.bottom - 1), None, "the divider is nothing");
        // Moved (while it slides in), the hits move with what is drawn.
        let moved = l.shifted(-20);
        let b = moved.state.unwrap().button;
        assert_eq!(moved.hit(mid(b).0, mid(b).1), Some(Hot::Resume));
    }

    #[test]
    fn the_strip_eases_between_heights() {
        assert_eq!(strip_height(0, 120, 0.0), 0);
        assert_eq!(strip_height(0, 120, 1.0), 120);
        assert_eq!(strip_height(120, 0, 0.5), 60);
        assert_eq!(strip_height(40, 90, 2.0), 90, "never past the end");
    }

    /// Renders the full chat with its control strip offscreen, in each state, both themes, 100 % and 150 %, into
    /// `FOXY_CHAT_GALLERY` as PNGs. Run with `cargo test -p foxy-face popup::tests::strip_gallery -- --ignored`.
    #[test]
    fn tab_walks_the_strip_buttons_and_back_to_the_input() {
        let m = StripMetrics::new(96, 60, 50);
        let l = strip_layout(0, 0, 400, Some(StripState::Paused), 2, &m);
        let targets = strip_targets(&l);
        assert_eq!(targets, vec![Hot::Resume, Hot::DoNow(0), Hot::Unqueue(0), Hot::DoNow(1), Hot::Unqueue(1)]);
        assert_eq!(strip_step(&targets, None, false), Some(Hot::Resume), "Tab from the input: the first button");
        assert_eq!(strip_step(&targets, None, true), Some(Hot::Unqueue(1)), "Shift+Tab from the input: the last");
        assert_eq!(strip_step(&targets, Some(Hot::Resume), false), Some(Hot::DoNow(0)));
        assert_eq!(strip_step(&targets, Some(Hot::Unqueue(1)), false), None, "past the end: back to the input");
        assert_eq!(strip_step(&targets, Some(Hot::Resume), true), None, "before the start: back to the input");
        assert_eq!(strip_step(&targets, Some(Hot::DoNow(7)), false), Some(Hot::Resume), "a row that went: start over");
        assert_eq!(strip_step(&[], None, false), None, "no strip: Tab stays the input's");
        let queue_only = strip_targets(&strip_layout(0, 0, 400, None, 1, &m));
        assert_eq!(queue_only, vec![Hot::DoNow(0), Hot::Unqueue(0)]);
    }

    #[test]
    #[ignore]
    fn strip_gallery() {
        use foxy_core::ControlPhase as P;
        let Ok(dir) = std::env::var("FOXY_CHAT_GALLERY") else { return };
        let _ = std::fs::create_dir_all(&dir);
        let long = "Book a table for four at the Italian place on Rue Oberkampf for Friday at 8 and send the confirmation to Léa";
        let queue = [
            "Then reply to Sarah's email about the Q4 numbers",
            long,
            "Rename the screenshots on the Desktop by date",
            "Empty the Downloads folder",
            "Check tomorrow's weather",
        ];
        let goal = "Write an email to Sarah with the Q4 report attached and ask her to review the totals".to_string();
        // The interruption state: its phase and how many requests are lined up (stopped tasks are resumable).
        let cv = |phase: P, n: usize| foxy_core::ControlView {
            phase,
            queue: queue.iter().take(n).map(|s| s.to_string()).collect(),
            resumable: (phase == P::Idle).then(|| goal.clone()),
            goal: (phase != P::Idle).then(|| goal.clone()),
        };
        let cases: Vec<(&str, foxy_core::ControlView, Option<Hot>)> = vec![
            ("paused", cv(P::Paused, 0), None),
            ("paused-hover", cv(P::Paused, 0), Some(Hot::Resume)),
            ("tookover", cv(P::TookOver, 0), None),
            ("stopped", cv(P::Idle, 0), None),
            ("stopped-hover", cv(P::Idle, 0), Some(Hot::Resume)),
            ("queue1", cv(P::Running, 1), None),
            ("queue5", cv(P::Running, 5), None),
            ("queue5-row", cv(P::Running, 5), Some(Hot::Queued(1))),
            ("queue5-donow", cv(P::Running, 5), Some(Hot::DoNow(0))),
            ("queue5-remove", cv(P::Running, 5), Some(Hot::Unqueue(2))),
            ("paused-queue2", cv(P::Paused, 2), None),
            ("none", cv(P::Running, 0), None),
            ("de-tookover-queue4", cv(P::TookOver, 4), Some(Hot::DoNow(1))),
            // The keyboard's ring (the name says where): Resume, then a row's Do now.
            ("focus-paused-queue2-resume", cv(P::Paused, 2), None),
            ("focus-queue5-donow1", cv(P::Running, 5), None),
            // Half way through opening: the strip slides out from under the header.
            ("paused-queue2-opening", cv(P::Paused, 2), None),
        ];
        let lines = [
            "you: Write an email to Sarah with the Q4 report attached and ask her to review the totals",
            "· Opening Outlook",
            "· Starting a new message",
            "· Typing the address sarah@example.com",
            "foxy: I've started the email to Sarah. I'm attaching **Q4-report-final.xlsx** from your Downloads folder now.",
            "· Attaching Q4-report-final.xlsx",
        ];
        for dpi in [96u32, 144] {
            for dark in [true, false] {
                for (name, v, hover) in &cases {
                    i18n::set(if name.starts_with("de-") { Lang::De } else { Lang::En });
                    let mut p = Popup::new(HWND::default(), HWND::default());
                    p.theme = if dark { theme::DARK } else { theme::LIGHT };
                    p.card = true;
                    p.apply_dpi(dpi);
                    for l in lines {
                        p.log.push_at(l, MAX_ENTRIES, 0);
                    }
                    p.log_ver += 1;
                    p.busy = v.phase != P::Idle;
                    p.control = v.clone();
                    p.strip_view = v.clone();
                    if name.ends_with("-opening") {
                        p.strip_anim = Instant::now().checked_sub(Duration::from_millis(60)).map(|at| (0, at));
                    }
                    let (w, h) = (win::scale(CARD.0, dpi), win::scale(CARD.1, dpi));
                    p.layout_for(w, h);
                    p.ensure_layout();
                    p.hover = *hover;
                    p.strip_focus = match *name {
                        "focus-paused-queue2-resume" => Some(Hot::Resume),
                        "focus-queue5-donow1" => Some(Hot::DoNow(1)),
                        _ => None,
                    };
                    p.tip_up = true;
                    let out = Dib::new(w, h).expect("dib");
                    assert!(p.paint(out.dc, RECT { left: 0, top: 0, right: w, bottom: h }));
                    let mut out = out;
                    // The input is a child window, not painted here: its cue stands in for it.
                    if let Some(f) = p.fonts.as_ref() {
                        text::draw_line(out.dc, f.ui.0, t(Msg::ChatCue), p.rects.edit, p.theme.muted, DT_LEFT);
                    }
                    let px: Vec<u32> = out.px().iter().map(|c| c | 0xFF00_0000).collect();
                    let theme_name = if dark { "dark" } else { "light" };
                    write_png(&format!("{dir}/{dpi}-{theme_name}-{name}.png"), w, h, &px);
                    // The log never starts above the strip's divider.
                    if let (Some(s), Some(l)) = (p.rects.strip, p.rects.log) {
                        assert_eq!(l.top, s.bottom, "{name}");
                    }
                }
            }
        }
        i18n::set(Lang::En);
    }

    /// A 32-bit `0xAARRGGBB` image as an RGBA PNG (stored, uncompressed: only for the gallery).
    fn write_png(path: &str, w: i32, h: i32, px: &[u32]) {
        fn crc(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc(&body).to_be_bytes());
        }
        let mut raw = Vec::with_capacity((w * h * 4 + h) as usize);
        for y in 0..h {
            raw.push(0);
            for x in 0..w {
                let c = px[(y * w + x) as usize];
                raw.extend_from_slice(&[(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8]);
            }
        }
        let mut z = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
        for (i, b) in blocks.iter().enumerate() {
            z.push(u8::from(i + 1 == blocks.len()));
            let n = b.len() as u16;
            z.extend_from_slice(&n.to_le_bytes());
            z.extend_from_slice(&(!n).to_le_bytes());
            z.extend_from_slice(b);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(w as u32).to_be_bytes());
        ihdr.extend_from_slice(&(h as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        std::fs::write(path, out).expect("png");
    }
}
