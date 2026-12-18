//! Top-level windows: listing, the target window, and the virtual screen.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use foxy_core::Rect;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

/// A visible top-level window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowInfo {
    /// The window handle as an integer (`HWND.0 as isize`).
    pub hwnd: isize,
    pub title: String,
    /// Executable file name, e.g. `notepad.exe` (empty if the process can't be opened).
    pub process: String,
    /// Window class name.
    pub class: String,
    /// Visible frame bounds (without the invisible resize border), physical pixels.
    pub rect: Rect,
    pub minimized: bool,
}

/// The bounding rectangle of all monitors, physical pixels.
pub fn virtual_screen() -> Rect {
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

/// Visible, titled, uncloaked, non-tool top-level windows of other processes, front to back (z-order).
pub fn list_windows() -> Vec<WindowInfo> {
    let me = current_pid();
    let all = all_top_level();
    // Forget the exe names of processes that no longer own any top-level window.
    let live: Vec<u32> = all.iter().map(|&h| pid_of(h)).collect();
    if let Ok(mut cache) = NAMES.lock()
        && let Some(cache) = cache.as_mut()
    {
        cache.retain_pids(&live);
    }
    all.into_iter()
        .filter(|&h| {
            // SAFETY: IsWindowVisible accepts any handle value.
            (unsafe { IsWindowVisible(h).as_bool() })
                && !is_tool_window(h)
                && !is_cloaked(h)
                && pid_of(h) != me
                && !window_title(h).trim().is_empty()
        })
        .map(window_info)
        .collect()
}

/// The window Foxy should look at: the foreground window, or, when that is Foxy's own UI (or nothing), the
/// first non-minimised window of another process in z-order.
pub fn target_window() -> Option<WindowInfo> {
    // SAFETY: GetForegroundWindow has no preconditions.
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_invalid() && pid_of(fg) != current_pid() {
        return Some(window_info(fg));
    }
    list_windows().into_iter().find(|w| !w.minimized)
}

/// Converts the integer form back into a handle.
pub(crate) fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

/// Full description of one window.
pub(crate) fn window_info(h: HWND) -> WindowInfo {
    WindowInfo {
        hwnd: h.0 as isize,
        title: window_title(h),
        process: process_name(pid_of(h)),
        class: class_name(h),
        rect: frame_rect(h),
        // SAFETY: IsIconic accepts any handle value.
        minimized: unsafe { IsIconic(h).as_bool() },
    }
}

fn all_top_level() -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the &mut Vec<HWND> passed below, alive for the whole EnumWindows call.
        let list = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        list.push(h);
        BOOL(1)
    }
    let mut list: Vec<HWND> = Vec::with_capacity(128);
    // SAFETY: the callback only touches `list`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut list as *mut Vec<HWND> as isize)) };
    list
}

fn current_pid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetCurrentProcessId() }
}

pub(crate) fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid is a valid out pointer.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

pub(crate) fn window_title(h: HWND) -> String {
    // SAFETY: the buffer is sized from GetWindowTextLengthW and passed as a slice.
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

pub(crate) fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buf is a valid writable slice.
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn is_tool_window(h: HWND) -> bool {
    // SAFETY: reading the extended style of any handle is safe.
    let ex = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    ex & WS_EX_TOOLWINDOW.0 != 0
}

fn is_cloaked(h: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes a DWORD into the 4-byte buffer we pass.
    let ok = unsafe {
        DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, size_of::<u32>() as u32)
    };
    ok.is_ok() && cloaked != 0
}

/// Visible frame bounds; falls back to GetWindowRect.
pub(crate) fn frame_rect(h: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes a RECT into the buffer we pass.
    let ok = unsafe {
        DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut c_void, size_of::<RECT>() as u32)
    };
    // SAFETY: r is a valid out pointer.
    if ok.is_err() && unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return Rect::default();
    }
    to_rect(&r)
}

pub(crate) fn to_rect(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

/// How long a cached exe name is trusted before the process is opened again. Bounds the damage of pid reuse
/// (a process exits and a new one gets its pid) to this window; reading the creation time to detect reuse
/// exactly would need the same `OpenProcess` the cache exists to avoid.
const NAME_TTL: Duration = Duration::from_secs(10);
/// More entries than this means something odd (thousands of windowed processes): start over.
const NAME_CACHE_MAX: usize = 512;

/// pid -> exe name, so a snapshot does not open every windowed process each time.
#[derive(Default)]
struct NameCache {
    map: HashMap<u32, (String, Instant)>,
}

impl NameCache {
    fn get(&self, pid: u32, now: Instant) -> Option<&str> {
        self.map
            .get(&pid)
            .filter(|(_, at)| now.saturating_duration_since(*at) < NAME_TTL)
            .map(|(name, _)| name.as_str())
    }

    fn put(&mut self, pid: u32, name: &str, now: Instant) {
        if self.map.len() >= NAME_CACHE_MAX && !self.map.contains_key(&pid) {
            self.map.clear();
        }
        self.map.insert(pid, (name.to_string(), now));
    }

    /// Keep only the pids in `live`.
    fn retain_pids(&mut self, live: &[u32]) {
        self.map.retain(|pid, _| live.contains(pid));
    }
}

static NAMES: Mutex<Option<NameCache>> = Mutex::new(None);

/// Executable file name of a process, e.g. `explorer.exe`; empty when it can't be read (elevated, exited).
/// Cached per pid (see [`NAME_TTL`]).
pub(crate) fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let now = Instant::now();
    if let Some(name) = NAMES.lock().ok().and_then(|c| c.as_ref().and_then(|c| c.get(pid, now)).map(str::to_string)) {
        return name;
    }
    let name = read_process_name(pid);
    if let Ok(mut cache) = NAMES.lock() {
        cache.get_or_insert_with(NameCache::default).put(pid, &name, now);
    }
    name
}

/// The full path of the program that owns a window ("C:\\Program Files\\…\\app.exe"), or "" when unknown.
pub fn process_path(window: isize) -> String {
    let pid = pid_of(hwnd(window));
    // SAFETY: the handle is closed before returning; the buffer and size describe a valid writable region.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size);
        let _ = CloseHandle(handle);
        if ok.is_err() {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..(size as usize).min(buf.len())])
    }
}

/// [`process_name`] without the cache: opens the process.
fn read_process_name(pid: u32) -> String {
    // SAFETY: the handle is closed before returning; the buffer and size describe a valid writable region.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size);
        let _ = CloseHandle(handle);
        if ok.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..(size as usize).min(buf.len())]);
        file_name(&path).to_string()
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The local date and time in words, e.g. "Thursday 17 December 2026, 14:05".
pub fn local_time() -> String {
    // SAFETY: no preconditions; fills a plain struct.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let day = DAYS.get(usize::from(t.wDayOfWeek)).unwrap_or(&"");
    let month = MONTHS.get(usize::from(t.wMonth).saturating_sub(1)).unwrap_or(&"");
    format!("{day} {} {month} {}, {:02}:{:02}", t.wDay, t.wYear, t.wHour, t.wMinute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_takes_last_component() {
        assert_eq!(file_name(r"C:\Windows\System32\notepad.exe"), "notepad.exe");
        assert_eq!(file_name("explorer.exe"), "explorer.exe");
    }

    #[test]
    fn name_cache_hits_expires_and_evicts() {
        let t = Instant::now();
        let mut c = NameCache::default();
        assert_eq!(c.get(7, t), None);
        c.put(7, "notepad.exe", t);
        c.put(8, "", t); // unreadable (elevated) names are cached too
        assert_eq!(c.get(7, t + Duration::from_secs(1)), Some("notepad.exe"));
        assert_eq!(c.get(8, t), Some(""));
        assert_eq!(c.get(7, t + NAME_TTL), None, "expired: the pid may have been reused");
        c.retain_pids(&[8, 9]);
        assert_eq!(c.get(7, t), None, "pid 7 owns no window any more");
        assert_eq!(c.get(8, t), Some(""));
    }

    #[test]
    fn name_cache_stays_small() {
        let t = Instant::now();
        let mut c = NameCache::default();
        for pid in 0..(NAME_CACHE_MAX as u32 + 10) {
            c.put(pid, "x.exe", t);
        }
        assert!(c.map.len() <= NAME_CACHE_MAX);
    }

    #[test]
    fn cached_process_name_matches_uncached() {
        let me = current_pid();
        let fresh = read_process_name(me);
        assert!(!fresh.is_empty());
        assert_eq!(process_name(me), fresh);
        assert_eq!(process_name(me), fresh, "second call is served from the cache");
    }

    #[test]
    fn virtual_screen_is_not_empty() {
        assert!(!virtual_screen().is_empty());
    }

    #[test]
    fn list_windows_excludes_own_process() {
        let me = current_pid();
        for w in list_windows() {
            assert_ne!(pid_of(hwnd(w.hwnd)), me);
            assert!(!w.title.trim().is_empty());
        }
    }
}
