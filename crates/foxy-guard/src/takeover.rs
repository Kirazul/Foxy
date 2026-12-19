//! Notices the user taking over: real mouse or keyboard input while Foxy is acting.
//!
//! Low-level hooks see every input event. Events Foxy injected carry `foxy_core::INPUT_TAG` in `dwExtraInfo`
//! and are ignored; anything else is the user. Every user event is reported to [`foxy_core::presence`] (so a
//! borrow of the real input stops at once and Foxy knows when their hands are still). What cancels the task
//! depends on the mode:
//!
//! - **Exclusive** (the shared cursor is off, and the MCP server): Foxy drives the real mouse, so any click,
//!   wheel turn, key or mouse move of more than 32 px cancels.
//! - **Shared** (default): Foxy has his own pointer and the user keeps working next to him. Moving the mouse,
//!   turning the wheel and typing never stop him, and neither does working in another app: a real click (any
//!   button) in the app Foxy works in is the user taking over and stops the task. Clicks in other apps, the
//!   taskbar or the desktop are the user's own (anywhere but Foxy's windows counts only while Foxy has no app yet).
//!   A real Esc stops it when the app Foxy works in is in front, or
//!   pressed twice within a second anywhere else; never in Foxy's own windows, whose UI decides (the full chat
//!   stops on Esc, the quick bar only closes). Foxy's own tagged presses never count (see [`esc_stops`]).
//!   Input during a borrow of the real input also interrupts the borrow (Foxy retries once the user is still)
//!   and is held back so it can't land in Foxy's window (see [`swallow_during_borrow`]).
//!
//! The Stop button, the tray and saying "stop" cancel in both modes (through [`Takeover::cancel`]).
//!
//! With [`Takeover::yield_clicks`] on (the app, `foxy do`), a real click in shared mode does not cancel: Foxy
//! pauses and hands the PC back ([`Takeover::yielded`]) until the user gives it back ([`Takeover::give_back`],
//! "continue"). Esc still stops.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use foxy_core::{INPUT_TAG, presence};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HHOOK, KBDLLHOOKSTRUCT,
    MSG, MSLLHOOKSTRUCT, SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WindowFromPoint,
};

/// Mouse travel (px) that counts as the user taking over. A nudge of the desk or a resting hand moves the cursor
/// 10–20 px and is ignored; reaching for the mouse moves it further. Any click, wheel or key still stops at once.
const MOVE_THRESHOLD: i32 = 32;
/// After arming, input is ignored this long (the key-up of the Enter that started the task, etc.).
const GRACE_MS: u64 = 350;

struct Shared {
    cancel: Arc<AtomicBool>,
    armed: AtomicBool,
    armed_at: AtomicU64,
    origin_x: AtomicI32,
    origin_y: AtomicI32,
    have_origin: AtomicBool,
    /// Shared-cursor rules instead of "any input cancels".
    shared: AtomicBool,
    /// What tripped the watcher last: kind (1 move, 2 button, 3 wheel, 4 key) and detail (pixels or key code).
    reason_kind: AtomicU32,
    reason_detail: AtomicI32,
    /// The process of the window Foxy works in (0: unknown): a real Esc there stops him.
    target_pid: AtomicU32,
    /// When the user last pressed Esc somewhere else (ms since the epoch), for the double Esc.
    last_esc: AtomicU64,
    /// Mouse buttons whose press was held back during a borrow (bit per button): their release is held back too.
    swallowed: AtomicU32,
    /// Shared mode: a click pauses (hands the PC back) instead of cancelling.
    yield_clicks: AtomicBool,
    /// The user clicked while Foxy worked next to them; he waits until [`Takeover::give_back`].
    yielded: AtomicBool,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The process-wide takeover watcher. Cheap to clone.
#[derive(Clone)]
pub struct Takeover {
    shared: &'static Shared,
}

impl Takeover {
    /// Start the watcher (once per process; later calls return the same watcher). It starts in exclusive mode.
    pub fn start() -> Takeover {
        let shared = SHARED.get_or_init(|| {
            std::thread::Builder::new()
                .name("foxy-takeover".into())
                .spawn(hook_thread)
                .expect("spawn takeover thread");
            Shared {
                cancel: Arc::new(AtomicBool::new(false)),
                armed: AtomicBool::new(false),
                armed_at: AtomicU64::new(0),
                origin_x: AtomicI32::new(0),
                origin_y: AtomicI32::new(0),
                have_origin: AtomicBool::new(false),
                shared: AtomicBool::new(false),
                reason_kind: AtomicU32::new(0),
                reason_detail: AtomicI32::new(0),
                target_pid: AtomicU32::new(0),
                last_esc: AtomicU64::new(0),
                swallowed: AtomicU32::new(0),
                yield_clicks: AtomicBool::new(false),
                yielded: AtomicBool::new(false),
            }
        });
        Takeover { shared }
    }

    /// Watch for the user (true) while Foxy acts, or stop watching (false), e.g. while waiting for approval.
    /// Arming again while armed changes nothing (the grace period and the pointer's origin stay as they were).
    pub fn arm(&self, on: bool) {
        let s = self.shared;
        if on && s.armed.load(Ordering::SeqCst) {
            return;
        }
        if on {
            s.armed_at.store(now_ms(), Ordering::SeqCst);
            s.have_origin.store(false, Ordering::SeqCst);
        }
        s.armed.store(on, Ordering::SeqCst);
    }

    /// Shared-cursor rules (true) or "any input cancels" (false). See the module docs.
    pub fn share(&self, on: bool) {
        self.shared.shared.store(on, Ordering::SeqCst);
    }

    /// True with the shared-cursor rules.
    pub fn is_shared(&self) -> bool {
        self.shared.shared.load(Ordering::SeqCst)
    }

    /// The window Foxy works in now (0: none): a real Esc while it is in front stops the task.
    pub fn target(&self, hwnd: isize) {
        self.shared.target_pid.store(if hwnd == 0 { 0 } else { window_pid(hwnd) }, Ordering::SeqCst);
    }

    /// The flag actions check; true means stop now.
    pub fn token(&self) -> Arc<AtomicBool> {
        self.shared.cancel.clone()
    }

    /// Clear a previous takeover before starting a new task.
    pub fn reset(&self) {
        self.shared.cancel.store(false, Ordering::SeqCst);
        self.shared.yielded.store(false, Ordering::SeqCst);
        self.shared.reason_kind.store(0, Ordering::SeqCst);
    }

    /// Shared mode: a real click pauses the task and hands the PC back (true), or stops it (false, the default).
    pub fn yield_clicks(&self, on: bool) {
        self.shared.yield_clicks.store(on, Ordering::SeqCst);
    }

    /// The user took the PC over with a click (shared mode, [`Takeover::yield_clicks`]): the task must wait.
    pub fn yielded(&self) -> bool {
        self.shared.yielded.load(Ordering::SeqCst)
    }

    /// The user gives the PC back: the task may go on, and the watch starts again (with its grace period).
    pub fn give_back(&self) {
        if self.shared.yielded.swap(false, Ordering::SeqCst) {
            self.arm(true);
        }
    }

    /// Ask everything to stop (the Stop button, the tray, Esc). A borrow of the real input stops too.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
        presence::interrupt();
    }

    pub fn taken_over(&self) -> bool {
        self.shared.cancel.load(Ordering::SeqCst)
    }

    /// What the user did that stopped Foxy last, in plain words (empty if nothing did).
    pub fn reason(&self) -> String {
        let d = self.shared.reason_detail.load(Ordering::SeqCst);
        let shared = self.shared.shared.load(Ordering::SeqCst);
        match self.shared.reason_kind.load(Ordering::SeqCst) {
            1 => format!("the mouse moved {d} px"),
            2 if shared => "you clicked".into(),
            2 => "a mouse button was pressed".into(),
            3 => "the mouse wheel turned".into(),
            4 if shared => "Esc was pressed".into(),
            4 => format!("a key was pressed (key code {d:#04x})"),
            _ => String::new(),
        }
    }
}

/// One user input event, as the shared rules see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Move,
    Button,
    Wheel,
}

const VK_ESCAPE: i32 = 0x1B;

/// Where a real click landed, for [`shared_stops`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClickOn {
    /// One of Foxy's own windows (chat, mic button, approval card, settings, tray): their own UI handles it.
    Foxy,
    /// The app Foxy works in.
    Target,
    /// Any other app, the taskbar or the desktop.
    Elsewhere,
}

/// Shared-cursor rule: does this user event stop the task? A click in the app Foxy works in does: that is the
/// user taking over. A click elsewhere is the user working next to him, unless Foxy has no app yet
/// (`target_known` false), when any click but one on Foxy's own windows counts. Esc is decided by [`esc_stops`].
/// Moves, wheel turns and other keys never do (also during a borrow).
pub(crate) fn shared_stops(input: Input, on: ClickOn, target_known: bool) -> bool {
    match input {
        Input::Button => match on {
            ClickOn::Foxy => false,
            ClickOn::Target => true,
            ClickOn::Elsewhere => !target_known,
        },
        Input::Move | Input::Wheel => false,
    }
}

/// Which window had the keyboard when the user pressed Esc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EscIn {
    /// The app Foxy works in.
    Target,
    /// One of Foxy's own windows (chat, quick bar, settings): their UI handles Esc.
    Foxy,
    /// Any other app: the user's own Esc (closing a menu, a dialog) unless pressed twice.
    Other,
}

/// How close two Esc presses must be to count as "stop" outside the app Foxy works in.
const DOUBLE_ESC_MS: u64 = 1000;

/// Shared-cursor rule for a real Esc: it stops the task in the app Foxy works in, never in Foxy's own windows (the
/// quick bar closes on Esc, the full chat stops by itself), and elsewhere only as a double Esc within a second
/// (`since_last`: milliseconds since the previous Esc there).
pub(crate) fn esc_stops(where_: EscIn, since_last: Option<u64>) -> bool {
    match where_ {
        EscIn::Target => true,
        EscIn::Foxy => false,
        EscIn::Other => since_last.is_some_and(|ms| ms <= DOUBLE_ESC_MS),
    }
}

/// The process owning a window (0 if none).
fn window_pid(hwnd: isize) -> u32 {
    let mut pid = 0u32;
    // SAFETY: plain lookup; any handle value is accepted.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut std::ffi::c_void), Some(&mut pid)) };
    pid
}

/// Where the keyboard is now, for [`esc_stops`].
fn esc_in(target_pid: u32) -> EscIn {
    // SAFETY: plain lookup with no preconditions.
    let front = window_pid(unsafe { GetForegroundWindow() }.0 as isize);
    if front == std::process::id() {
        EscIn::Foxy
    } else if front != 0 && front == target_pid {
        EscIn::Target
    } else {
        EscIn::Other
    }
}

/// Window classes of the shell itself (taskbars, desktop): Explorer windows share their process, but a click
/// there is never a click in the folder Foxy works in.
const SHELL_CLASSES: [&str; 5] = ["Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Progman", "WorkerW", "NotifyIconOverflowWindow"];

/// What is under a screen point: one of Foxy's own windows, the app he works in (`target_pid`, 0: none), or
/// anything else. Local window-manager lookups only: nothing is sent to other apps from the hook.
fn click_on(x: i32, y: i32, target_pid: u32) -> ClickOn {
    // SAFETY: plain lookups; all accept any point and handle.
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_invalid() {
            return ClickOn::Elsewhere;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == std::process::id() {
            return ClickOn::Foxy;
        }
        if target_pid == 0 || pid != target_pid {
            return ClickOn::Elsewhere;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(GetAncestor(h, GA_ROOT), &mut class).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if SHELL_CLASSES.contains(&class.as_str()) { ClickOn::Elsewhere } else { ClickOn::Target }
    }
}

/// During a borrow of the real input, the user's moves, presses and wheel turns are held back (the borrow stops
/// at once and Foxy gives the input back): otherwise a key they press would land in Foxy's window, which is in
/// front for those few milliseconds, and a move would shift Foxy's click. Key releases always pass, so nothing
/// stays stuck down.
pub(crate) fn swallow_during_borrow(borrowing: bool, msg: u32) -> bool {
    borrowing
        && matches!(
            msg,
            WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_KEYDOWN | WM_SYSKEYDOWN
        )
}

/// The bit of a mouse button message (down or up) in the "swallowed presses" mask, 0 for other messages.
fn button_bit(msg: u32) -> u32 {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP => 1,
        WM_RBUTTONDOWN | WM_RBUTTONUP => 2,
        WM_MBUTTONDOWN | WM_MBUTTONUP => 4,
        WM_XBUTTONDOWN | WM_XBUTTONUP => 8,
        _ => 0,
    }
}

/// Mouse messages during and after a borrow: whether to hold this one back, and the new mask of presses held back.
/// A press held back during a borrow has its release held back too (even once the borrow is over), so the app never
/// sees a release without its press; a release whose press got through always passes.
pub(crate) fn swallow_mouse(borrowing: bool, msg: u32, mask: u32) -> (bool, u32) {
    let bit = button_bit(msg);
    let up = matches!(msg, WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP);
    if up {
        return (mask & bit != 0, mask & !bit);
    }
    let swallow = swallow_during_borrow(borrowing, msg);
    (swallow, if swallow { mask | bit } else { mask })
}

fn user_input(foxy: bool) -> bool {
    let Some(s) = SHARED.get() else { return false };
    if foxy || !s.armed.load(Ordering::Relaxed) {
        return false;
    }
    now_ms().saturating_sub(s.armed_at.load(Ordering::Relaxed)) > GRACE_MS
}

fn trip(kind: u32, detail: i32) {
    if let Some(s) = SHARED.get() {
        s.reason_kind.store(kind, Ordering::SeqCst);
        s.reason_detail.store(detail, Ordering::SeqCst);
        s.cancel.store(true, Ordering::SeqCst);
        s.armed.store(false, Ordering::SeqCst);
        presence::interrupt();
    }
}

/// A click while Foxy works next to the user: he pauses and hands the PC back (the borrow in progress stops; the
/// watch stops until the PC is given back, so the user can click freely meanwhile).
fn hand_back() {
    if let Some(s) = SHARED.get() {
        s.reason_kind.store(2, Ordering::SeqCst);
        s.yielded.store(true, Ordering::SeqCst);
        s.armed.store(false, Ordering::SeqCst);
        presence::interrupt();
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_MOUSE_LL with code >= 0, lparam points to a valid MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let foxy = m.dwExtraInfo == INPUT_TAG;
        let msg = wparam.0 as u32;
        if !foxy {
            presence::user_input();
        }
        let input = match msg {
            WM_MOUSEMOVE => Input::Move,
            WM_MOUSEWHEEL => Input::Wheel,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => Input::Button,
            _ => Input::Move,
        };
        let is_down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN);
        if let Some(s) = SHARED.get()
            && user_input(foxy)
        {
            if s.shared.load(Ordering::Relaxed) {
                // Only presses are looked at: moves and wheel turns are the user's own business.
                let target = s.target_pid.load(Ordering::Relaxed);
                if is_down && shared_stops(input, click_on(m.pt.x, m.pt.y, target), target != 0) {
                    if s.yield_clicks.load(Ordering::Relaxed) { hand_back() } else { trip(2, 0) }
                }
            } else if msg == WM_MOUSEMOVE {
                if !s.have_origin.swap(true, Ordering::Relaxed) {
                    s.origin_x.store(m.pt.x, Ordering::Relaxed);
                    s.origin_y.store(m.pt.y, Ordering::Relaxed);
                } else {
                    let dx = m.pt.x - s.origin_x.load(Ordering::Relaxed);
                    let dy = m.pt.y - s.origin_y.load(Ordering::Relaxed);
                    if dx * dx + dy * dy > MOVE_THRESHOLD * MOVE_THRESHOLD {
                        trip(1, f64::from(dx * dx + dy * dy).sqrt() as i32);
                    }
                }
            } else if msg == WM_MOUSEWHEEL {
                trip(3, 0);
            } else if is_down {
                trip(2, 0);
            }
        } else if foxy && let Some(s) = SHARED.get() {
            // Foxy moved the mouse: the user's reference point moves with it.
            s.origin_x.store(m.pt.x, Ordering::Relaxed);
            s.origin_y.store(m.pt.y, Ordering::Relaxed);
            s.have_origin.store(true, Ordering::Relaxed);
        }
        // Checked after the rules above, so a real click stops Foxy even in the middle of a borrow.
        if !foxy && let Some(s) = SHARED.get() {
            let (swallow, mask) = swallow_mouse(presence::borrowing(), msg, s.swallowed.load(Ordering::Relaxed));
            s.swallowed.store(mask, Ordering::Relaxed);
            if swallow {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL with code >= 0, lparam points to a valid KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let foxy = k.dwExtraInfo == INPUT_TAG;
        let msg = wparam.0 as u32;
        if !foxy {
            presence::user_input();
        }
        // Only the user's own keys count: Foxy's presses carry the tag, so his Esc never stops him.
        if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN)
            && user_input(foxy)
            && let Some(s) = SHARED.get()
        {
            if s.shared.load(Ordering::Relaxed) {
                if k.vkCode as i32 == VK_ESCAPE {
                    let now = now_ms();
                    let where_ = esc_in(s.target_pid.load(Ordering::Relaxed));
                    let last = s.last_esc.swap(if where_ == EscIn::Other { now } else { 0 }, Ordering::Relaxed);
                    let since = (last != 0).then(|| now.saturating_sub(last));
                    if esc_stops(where_, since) {
                        trip(4, k.vkCode as i32);
                    }
                }
            } else {
                trip(4, k.vkCode as i32);
            }
        }
        // Checked after the rules above, so a real Esc stops Foxy even in the middle of a borrow.
        if !foxy && swallow_during_borrow(presence::borrowing(), msg) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Owns the hooks. Low-level hooks are called on the installing thread, which must pump messages.
fn hook_thread() {
    // SAFETY: installing global low-level hooks with procs that live for the whole program.
    let hooks: Vec<HHOOK> = unsafe {
        [SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0), SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0)]
            .into_iter()
            .filter_map(Result::ok)
            .collect()
    };
    if hooks.len() < 2 {
        eprintln!("foxy-guard: could not install input hooks; takeover detection is limited");
    }
    let mut msg = MSG::default();
    // SAFETY: standard message loop on this thread.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_the_shared_cursor_a_click_in_foxys_app_stops_and_keys_dont() {
        assert!(shared_stops(Input::Button, ClickOn::Target, true), "a real click in the app Foxy works in is a take-over");
        assert!(!shared_stops(Input::Button, ClickOn::Elsewhere, true), "a click in another app is the user working next to him");
        assert!(shared_stops(Input::Button, ClickOn::Elsewhere, false), "before Foxy has an app, any click is a take-over");
        assert!(!shared_stops(Input::Button, ClickOn::Foxy, false), "clicks on Foxy's own windows are his UI's business");
        for input in [Input::Move, Input::Wheel] {
            assert!(!shared_stops(input, ClickOn::Target, true), "{input:?} never stops the task");
        }
    }

    #[test]
    fn esc_stops_in_the_target_app_or_twice_elsewhere_never_in_foxys_windows() {
        assert!(esc_stops(EscIn::Target, None), "Esc in the app Foxy works in");
        assert!(!esc_stops(EscIn::Other, None), "one Esc closing the user's own menu elsewhere");
        assert!(!esc_stops(EscIn::Other, Some(1500)), "two Esc far apart");
        assert!(esc_stops(EscIn::Other, Some(400)), "a double Esc within a second anywhere");
        assert!(!esc_stops(EscIn::Foxy, None), "Esc in the quick bar only closes it");
        assert!(!esc_stops(EscIn::Foxy, Some(100)), "not even twice: the chat's own UI decides");
    }

    #[test]
    fn a_release_is_held_back_only_when_its_press_was() {
        let (swallow, mask) = swallow_mouse(true, WM_LBUTTONDOWN, 0);
        assert!(swallow && mask == 1, "the press during a borrow is held back");
        let (swallow, mask) = swallow_mouse(false, WM_LBUTTONUP, mask);
        assert!(swallow && mask == 0, "so is its release, even after the borrow");
        assert_eq!(swallow_mouse(false, WM_LBUTTONUP, 0), (false, 0), "a release whose press got through passes");
        assert_eq!(swallow_mouse(true, WM_RBUTTONUP, 1), (false, 1), "another button's release passes");
        assert_eq!(swallow_mouse(true, WM_MOUSEMOVE, 0), (true, 0));
    }

    #[test]
    fn clicks_on_this_process_are_recognised() {
        assert_eq!(click_on(-1_000_000, -1_000_000, 0), ClickOn::Elsewhere, "nothing is under a point far off screen");
    }

    #[test]
    fn a_borrow_holds_back_presses_but_never_releases() {
        assert!(swallow_during_borrow(true, WM_KEYDOWN) && swallow_during_borrow(true, WM_LBUTTONDOWN));
        assert!(swallow_during_borrow(true, WM_MOUSEMOVE));
        assert!(!swallow_during_borrow(true, 0x0101), "WM_KEYUP passes");
        assert!(!swallow_during_borrow(true, 0x0202), "WM_LBUTTONUP passes");
        assert!(!swallow_during_borrow(false, WM_KEYDOWN), "outside a borrow nothing is held back");
    }
}
