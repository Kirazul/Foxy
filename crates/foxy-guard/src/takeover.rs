//! Notices the user taking over: real mouse or keyboard input while Foxy is acting.
//!
//! Low-level hooks see every input event. Events Foxy injected carry `foxy_core::INPUT_TAG` in `dwExtraInfo`
//! and are ignored; anything else is the user. Every user event is reported to [`foxy_core::presence`] (so a
//! borrow of the real input stops at once and Foxy knows when their hands are still). What cancels the task
//! depends on the mode:
//!
//! - **Exclusive** (the shared cursor is off, and the MCP server): Foxy drives the real mouse, so any click,
//!   wheel turn, key or mouse move of more than 32 px cancels.
//! - **Shared** (default): Foxy has his own pointer and the user keeps working next to him. The user's mouse and
//!   keyboard never stop the task, in any window; only a real Esc does (Foxy's own tagged Esc presses don't
//!   count). When the user works inside the window Foxy works in, the hook notes it
//!   ([`foxy_core::presence::user_in_work`]) and Foxy yields until they have been still there for a moment.
//!   Input during a borrow of the real mouse only interrupts the borrow (Foxy retries once the user is still) and
//!   is held back so it can't land in Foxy's window (see [`swallow_during_borrow`]).
//!
//! The Stop button, the tray and saying "stop" cancel in both modes (through [`Takeover::cancel`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use foxy_core::{INPUT_TAG, presence};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EnumWindows, GA_ROOTOWNER, GWL_EXSTYLE, GetAncestor, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, HHOOK, IsWindowVisible, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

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
    /// The top-level window Foxy works in (0 = unknown), for the shared rules.
    work: AtomicIsize,
    /// What tripped the watcher last: kind (1 move, 2 button, 3 wheel, 4 key) and detail (pixels or key code).
    reason_kind: AtomicU32,
    reason_detail: AtomicI32,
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
                work: AtomicIsize::new(0),
                reason_kind: AtomicU32::new(0),
                reason_detail: AtomicI32::new(0),
            }
        });
        Takeover { shared }
    }

    /// Watch for the user (true) while Foxy acts, or stop watching (false), e.g. while waiting for approval.
    pub fn arm(&self, on: bool) {
        let s = self.shared;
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

    /// The top-level window Foxy works in now (0 when unknown): in shared mode the user clicking, scrolling or
    /// typing in it makes Foxy wait until they are done.
    pub fn work_window(&self, hwnd: isize) {
        self.shared.work.store(hwnd, Ordering::SeqCst);
    }

    /// The flag actions check; true means stop now.
    pub fn token(&self) -> Arc<AtomicBool> {
        self.shared.cancel.clone()
    }

    /// Clear a previous takeover before starting a new task.
    pub fn reset(&self) {
        self.shared.cancel.store(false, Ordering::SeqCst);
        self.shared.reason_kind.store(0, Ordering::SeqCst);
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
    Key,
}

const VK_ESCAPE: i32 = 0x1B;

/// Shared-cursor rule: does this user event stop the task? Only a real Esc does; moves, clicks, wheel turns and
/// other keys never do, wherever they happen (also during a borrow).
pub(crate) fn shared_stops(input: Input, key: i32) -> bool {
    input == Input::Key && key == VK_ESCAPE
}

/// Shared-cursor rule: does this user event mean they are working inside Foxy's window (so he yields)? Presses,
/// keys and wheel turns there do; moves just pass over it. `in_work` says whether the event happened there (for
/// the mouse: the window under the pointer; for a key: the window in front).
pub(crate) fn shared_yields(input: Input, in_work: bool) -> bool {
    in_work && input != Input::Move
}

/// True when two top-level windows belong to the same app window family: the same window, or one owns the other
/// (a dialog and its main window). Compares their root owners.
pub(crate) fn same_family(root_owner_a: isize, root_owner_b: isize) -> bool {
    root_owner_a != 0 && root_owner_a == root_owner_b
}

fn root_owner(h: HWND) -> isize {
    // SAFETY: GetAncestor accepts any handle value.
    unsafe { GetAncestor(h, GA_ROOTOWNER) }.0 as isize
}

/// The top-level window under a screen point, in z-order, ignoring click-through windows (Foxy's overlays),
/// hidden and cloaked ones. Only local window-manager calls: nothing is sent to other apps from the hook.
fn top_window_at(x: i32, y: i32) -> isize {
    struct Search {
        pt: POINT,
        found: isize,
    }
    unsafe extern "system" fn visit(h: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the &mut Search passed below, alive for the whole enumeration.
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut r = RECT::default();
        let mut cloaked = 0u32;
        // SAFETY: plain queries on a window handle; each writes only into the locals passed.
        let hit = unsafe {
            IsWindowVisible(h).as_bool()
                && GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 == 0
                && GetWindowRect(h, &mut r).is_ok()
                && s.pt.x >= r.left
                && s.pt.x < r.right
                && s.pt.y >= r.top
                && s.pt.y < r.bottom
                && !(DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok() && cloaked != 0)
        };
        if hit {
            s.found = h.0 as isize;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut s = Search { pt: POINT { x, y }, found: 0 };
    // SAFETY: the callback only touches `s`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut s as *mut Search as isize)) };
    s.found
}

/// Whether the user's event happened in Foxy's window (see [`shared_takes_over`]).
fn in_work_window(s: &Shared, input: Input, pt: (i32, i32)) -> bool {
    let work = s.work.load(Ordering::Relaxed);
    if work == 0 {
        return false;
    }
    let work_family = root_owner(HWND(work as *mut c_void));
    let at = match input {
        Input::Button | Input::Wheel => top_window_at(pt.0, pt.1),
        // SAFETY: no preconditions.
        Input::Key => unsafe { GetForegroundWindow() }.0 as isize,
        Input::Move => return false,
    };
    at != 0 && same_family(root_owner(HWND(at as *mut c_void)), work_family)
}

/// During a borrow of the real input, the user's moves, presses and wheel turns are held back (the borrow stops
/// at once and Foxy gives the input back): otherwise a key they press would land in Foxy's window, which is in
/// front for those few milliseconds, and a move would shift Foxy's click. Releases always pass, so nothing stays
/// stuck down.
pub(crate) fn swallow_during_borrow(borrowing: bool, msg: u32) -> bool {
    borrowing
        && matches!(
            msg,
            WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_KEYDOWN | WM_SYSKEYDOWN
        )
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

/// The shared rules for one user event: Esc stops the task; work inside Foxy's window makes him yield.
fn shared_event(s: &Shared, input: Input, pt: (i32, i32), key: i32) {
    if shared_stops(input, key) {
        trip(4, key);
        return;
    }
    // Cheap checks first: the window lookup only runs for presses, wheel turns and keys.
    if input != Input::Move && shared_yields(input, in_work_window(s, input, pt)) {
        presence::user_in_work();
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
            if swallow_during_borrow(presence::borrowing(), msg) {
                return LRESULT(1);
            }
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
                if msg == WM_MOUSEWHEEL || is_down {
                    shared_event(s, input, (m.pt.x, m.pt.y), 0);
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
                shared_event(s, Input::Key, (0, 0), k.vkCode as i32);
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
    fn with_the_shared_cursor_only_esc_stops() {
        assert!(shared_stops(Input::Key, VK_ESCAPE));
        for key in [0x0D, 0x41, 0x20, 0x11] {
            assert!(!shared_stops(Input::Key, key), "key {key:#x} never stops the task");
        }
        for input in [Input::Move, Input::Button, Input::Wheel] {
            assert!(!shared_stops(input, VK_ESCAPE), "{input:?} never stops the task");
        }
    }

    #[test]
    fn working_in_foxys_window_makes_him_yield() {
        for input in [Input::Button, Input::Key, Input::Wheel] {
            assert!(shared_yields(input, true), "{input:?} in Foxy's window");
            assert!(!shared_yields(input, false), "{input:?} elsewhere: the user works next to Foxy");
        }
        assert!(!shared_yields(Input::Move, true), "passing over the window is not working in it");
    }

    #[test]
    fn a_borrow_holds_back_presses_but_never_releases() {
        assert!(swallow_during_borrow(true, WM_KEYDOWN) && swallow_during_borrow(true, WM_LBUTTONDOWN));
        assert!(swallow_during_borrow(true, WM_MOUSEMOVE));
        assert!(!swallow_during_borrow(true, 0x0101), "WM_KEYUP passes");
        assert!(!swallow_during_borrow(true, 0x0202), "WM_LBUTTONUP passes");
        assert!(!swallow_during_borrow(false, WM_KEYDOWN), "outside a borrow nothing is held back");
    }

    #[test]
    fn dialogs_belong_to_their_window() {
        assert!(same_family(0x10, 0x10));
        assert!(!same_family(0x10, 0x20));
        assert!(!same_family(0, 0), "an unknown window is never Foxy's");
    }

    #[test]
    fn nothing_is_under_a_point_far_off_screen() {
        assert_eq!(top_window_at(-1_000_000, -1_000_000), 0);
    }
}
