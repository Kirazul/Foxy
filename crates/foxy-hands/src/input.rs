//! Tagged `SendInput` events, cancellable pauses, and small shared helpers.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use foxy_core::{INPUT_TAG, Rect};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowTextW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::Cancelled;

/// Returns `Err(Cancelled)` when the flag is set.
pub(crate) fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) { Err(Cancelled.into()) } else { Ok(()) }
}

/// Sleeps `ms` milliseconds, waking every few ms to honour `cancel`.
pub(crate) fn pause(ms: u64, cancel: &AtomicBool) -> Result<()> {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        check(cancel)?;
        let now = Instant::now();
        if now >= end {
            return Ok(());
        }
        std::thread::sleep((end - now).min(Duration::from_millis(10)));
    }
}

/// The top-level window that currently has the foreground (null if none).
pub(crate) fn foreground_root() -> HWND {
    // SAFETY: both calls accept any handle value.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return fg;
        }
        let root = GetAncestor(fg, GA_ROOT);
        if root.is_invalid() { fg } else { root }
    }
}

/// When `expected` is set, fails unless that window is still in front. Checked right before keystrokes, so
/// text never follows the focus into another window (e.g. when the user switches apps mid-typing).
pub(crate) fn ensure_foreground(expected: Option<HWND>) -> Result<()> {
    let Some(want) = expected else { return Ok(()) };
    let now = foreground_root();
    if now == want {
        return Ok(());
    }
    let mut buf = [0u16; 256];
    // SAFETY: valid buffer; any handle value is accepted.
    let n = unsafe { GetWindowTextW(now, &mut buf) }.max(0) as usize;
    let title = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    Err(FocusLost { now: title }.into())
}

/// Another window came to the front while Foxy was sending keys to his: he stopped before the next key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusLost {
    /// The title of the window in front now.
    pub now: String,
}

impl std::fmt::Display for FocusLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stopped: the window in front changed (now \"{}\"), so no more keys were sent", self.now)
    }
}

impl std::error::Error for FocusLost {}

/// Sends events in one batch. Every event carries `INPUT_TAG`.
pub(crate) fn send(events: &[INPUT]) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    // SAFETY: `events` is a valid slice of fully initialised INPUT structs.
    let sent = unsafe { SendInput(events, size_of::<INPUT>() as i32) };
    if sent as usize != events.len() {
        bail!("Windows blocked the input ({sent} of {} events sent); the target may be running as administrator", events.len());
    }
    Ok(())
}

/// A tagged mouse event.
pub(crate) fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: INPUT_TAG } },
    }
}

/// A tagged keyboard event for a virtual key (with its scan code, which some apps read).
pub(crate) fn vk_event(vk: u16, extended: bool, up: bool) -> INPUT {
    // SAFETY: MapVirtualKeyW only reads the keyboard layout.
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(vk, scan, flags)
}

/// A tagged raw keyboard event.
pub(crate) fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INPUT_TAG },
        },
    }
}

/// The bounding rectangle of all monitors, physical pixels.
pub(crate) fn virtual_screen() -> Rect {
    // SAFETY: GetSystemMetrics has no preconditions.
    unsafe {
        Rect::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Current cursor position, if Windows reports one.
pub(crate) fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: p is a valid out pointer.
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

/// Maps a pixel to `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` coordinates (0..=65535 over the virtual
/// screen). Aims a quarter pixel into the target so both truncating and rounding mappings land on it.
pub(crate) fn normalize(x: i32, y: i32, vs: Rect) -> (i32, i32) {
    let axis = |p: i32, origin: i32, size: i32| -> i32 {
        let size = size.max(1) as i64;
        let p = (p - origin).clamp(0, size as i32 - 1) as i64;
        (((4 * p + 1) * 65536) / (4 * size)).clamp(0, 65535) as i32
    };
    (axis(x, vs.x, vs.w), axis(y, vs.y, vs.h))
}

/// Raises the system timer resolution to 1 ms while alive, for smooth, accurately timed motion.
pub(crate) struct FineTimer;

impl FineTimer {
    pub fn new() -> FineTimer {
        // SAFETY: balanced by timeEndPeriod in Drop.
        unsafe { timeBeginPeriod(1) };
        FineTimer
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        // SAFETY: matches the timeBeginPeriod in new().
        unsafe { timeEndPeriod(1) };
    }
}

/// Tiny xorshift generator: enough randomness for human-like jitter, no extra dependency.
pub(crate) fn random() -> f64 {
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut s = STATE.load(Ordering::Relaxed);
    if s == 0 {
        s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
    }
    s ^= s << 13;
    s ^= s >> 7;
    s ^= s << 17;
    STATE.store(s, Ordering::Relaxed);
    (s >> 11) as f64 / (1u64 << 53) as f64
}

/// A random integer in `lo..=hi`.
pub(crate) fn random_between(lo: u64, hi: u64) -> u64 {
    lo + (random() * (hi - lo + 1) as f64) as u64 % (hi - lo + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows maps normalised coordinates to pixels by scaling (truncating or rounding).
    fn back(n: i32, origin: i32, size: i32, round: bool) -> i32 {
        let v = n as f64 * size as f64 / 65536.0;
        origin + if round { v.round() as i32 } else { v.floor() as i32 }
    }

    #[test]
    fn normalize_lands_on_every_pixel() {
        for vs in [Rect::new(0, 0, 1920, 1080), Rect::new(-1920, -200, 4480, 1440), Rect::new(0, 0, 7, 3)] {
            for x in [vs.x, vs.x + 1, vs.x + vs.w / 3, vs.x + vs.w - 1] {
                let (nx, _) = normalize(x, vs.y, vs);
                assert_eq!(back(nx, vs.x, vs.w, false), x, "truncating {vs:?} x={x}");
                assert_eq!(back(nx, vs.x, vs.w, true), x, "rounding {vs:?} x={x}");
            }
            for y in [vs.y, vs.y + vs.h - 1] {
                let (_, ny) = normalize(vs.x, y, vs);
                assert_eq!(back(ny, vs.y, vs.h, false), y);
            }
        }
    }

    #[test]
    fn normalize_clamps_outside_points() {
        let vs = Rect::new(0, 0, 100, 100);
        assert_eq!(normalize(-50, 500, vs), normalize(0, 99, vs));
    }

    #[test]
    fn random_is_in_range() {
        for _ in 0..1000 {
            let r = random();
            assert!((0.0..1.0).contains(&r));
            let n = random_between(30, 60);
            assert!((30..=60).contains(&n));
        }
    }

    #[test]
    fn check_and_pause_honour_cancel() {
        let flag = AtomicBool::new(true);
        assert!(check(&flag).unwrap_err().downcast_ref::<Cancelled>().is_some());
        let t = Instant::now();
        assert!(pause(1000, &flag).is_err());
        assert!(t.elapsed() < Duration::from_millis(100));
        flag.store(false, Ordering::SeqCst);
        assert!(pause(5, &flag).is_ok());
    }
}
