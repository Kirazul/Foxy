//! Notices the user taking over: real mouse or keyboard input while Foxy is acting.
//!
//! Low-level hooks see every input event. Events Foxy injected carry `foxy_core::INPUT_TAG` in `dwExtraInfo`
//! and are ignored; anything else while armed is the user, and sets the cancel flag at once.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use foxy_core::INPUT_TAG;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, SetWindowsHookExW,
    TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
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
    /// Start the watcher (once per process; later calls return the same watcher).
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

    /// The flag actions check; true means stop now.
    pub fn token(&self) -> Arc<AtomicBool> {
        self.shared.cancel.clone()
    }

    /// Clear a previous takeover before starting a new task.
    pub fn reset(&self) {
        self.shared.cancel.store(false, Ordering::SeqCst);
    }

    /// Ask everything to stop (the Stop button, the tray, Esc).
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
    }

    pub fn taken_over(&self) -> bool {
        self.shared.cancel.load(Ordering::SeqCst)
    }

    /// What the user did that stopped Foxy last, in plain words (empty if nothing did).
    pub fn reason(&self) -> String {
        let d = self.shared.reason_detail.load(Ordering::SeqCst);
        match self.shared.reason_kind.load(Ordering::SeqCst) {
            1 => format!("the mouse moved {d} px"),
            2 => "a mouse button was pressed".into(),
            3 => "the mouse wheel turned".into(),
            4 => format!("a key was pressed (key code {d:#04x})"),
            _ => String::new(),
        }
    }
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
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_MOUSE_LL with code >= 0, lparam points to a valid MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let foxy = m.dwExtraInfo == INPUT_TAG;
        if user_input(foxy) {
            let msg = wparam.0 as u32;
            if msg == WM_MOUSEMOVE {
                if let Some(s) = SHARED.get() {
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
                }
            } else if msg == WM_MOUSEWHEEL {
                trip(3, 0);
            } else if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
                trip(2, 0);
            }
        } else if foxy {
            // Foxy moved the mouse: the user's reference point moves with it.
            if let Some(s) = SHARED.get() {
                s.origin_x.store(m.pt.x, Ordering::Relaxed);
                s.origin_y.store(m.pt.y, Ordering::Relaxed);
                s.have_origin.store(true, Ordering::Relaxed);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL with code >= 0, lparam points to a valid KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && user_input(k.dwExtraInfo == INPUT_TAG) {
            trip(4, k.vkCode as i32);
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
