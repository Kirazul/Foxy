//! Bringing a window to the front.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE,
    SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

use crate::input::{send, vk_event};

const VK_MENU: u16 = 0x12;

/// The window that has the foreground right now, as an integer handle (`HWND.0 as isize`); 0 if none.
pub fn foreground_window() -> isize {
    // SAFETY: GetForegroundWindow has no preconditions.
    unsafe { GetForegroundWindow() }.0 as isize
}

/// The id of the process that owns window `hwnd`; 0 if the handle is not a window.
pub fn window_process_id(hwnd: isize) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid is a valid out pointer; any handle value is accepted.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid)) };
    pid
}

/// Brings a top-level window to the front (restoring it if minimised) and checks that it got there.
pub fn focus_window(hwnd: isize) -> Result<()> {
    let h = HWND(hwnd as *mut c_void);
    // SAFETY: all calls accept any handle value; IsWindow guards against stale handles.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            bail!("window {hwnd:#x} no longer exists");
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if is_front(h) {
            return Ok(());
        }
        // Windows lets the process that sent the last input change the foreground window: holding Alt (tagged,
        // so the takeover watcher ignores it) satisfies that rule without opening any menu.
        let _ = SetForegroundWindow(h);
        if !wait_front(h, Duration::from_millis(60)) {
            send(&[vk_event(VK_MENU, false, false)])?;
            let _ = SetForegroundWindow(h);
            let _ = BringWindowToTop(h);
            send(&[vk_event(VK_MENU, false, true)])?;
        }
    }
    if wait_front(h, Duration::from_millis(500)) {
        Ok(())
    } else {
        Err(anyhow!("Windows did not let \"{}\" come to the front", title(h)))
    }
}

/// Focuses the first visible window (front to back) whose title contains `substr`, ignoring case, and returns
/// its full title.
pub fn focus_by_title(substr: &str) -> Result<String> {
    let needle = substr.trim().to_lowercase();
    if needle.is_empty() {
        bail!("no window title given");
    }
    let (h, full) = candidate_windows()
        .into_iter()
        .map(|h| (h, title(h)))
        .find(|(_, t)| t.to_lowercase().contains(&needle))
        .ok_or_else(|| anyhow!("no open window has \"{substr}\" in its title"))?;
    focus_window(h.0 as isize)?;
    Ok(full)
}

fn is_front(h: HWND) -> bool {
    // SAFETY: both calls accept any handle value.
    unsafe {
        let fg = GetForegroundWindow();
        fg == h || GetAncestor(fg, GA_ROOT) == h
    }
}

fn wait_front(h: HWND, within: Duration) -> bool {
    let end = Instant::now() + within;
    loop {
        if is_front(h) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn title(h: HWND) -> String {
    // SAFETY: the buffer is sized from GetWindowTextLengthW.
    unsafe {
        let len = GetWindowTextLengthW(h);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }
}

/// Visible, titled, uncloaked, non-tool top-level windows of other processes, front to back.
fn candidate_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the &mut Vec<HWND> passed below, alive for the whole enumeration.
        unsafe { (*(lparam.0 as *mut Vec<HWND>)).push(h) };
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::with_capacity(128);
    // SAFETY: the callback only touches `all`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize)) };
    // SAFETY: no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    all.into_iter()
        .filter(|&h| {
            let mut pid = 0u32;
            let mut cloaked = 0u32;
            // SAFETY: each call accepts any handle value and writes only into the locals passed.
            unsafe {
                GetWindowThreadProcessId(h, Some(&mut pid));
                let tool = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
                let is_cloaked = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4)
                    .is_ok()
                    && cloaked != 0;
                IsWindowVisible(h).as_bool() && !tool && !is_cloaked && pid != me && GetWindowTextLengthW(h) > 0
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_window_and_its_process() {
        // Read-only: whatever is in front belongs to some process; a non-window has none.
        let fg = foreground_window();
        if fg != 0 {
            assert_ne!(window_process_id(fg), 0);
        }
        assert_eq!(window_process_id(0x1), 0);
    }
}
