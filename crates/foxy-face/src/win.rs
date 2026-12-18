//! Small Win32 helpers shared by every Foxy window: classes, monitors and DPI, DWM attributes, fonts,
//! foreground handling and a 32-bit DIB for layered windows.

use std::ffi::c_void;
use std::sync::OnceLock;

use foxy_core::Rect;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, GetMonitorInfoW, GetTextFaceW, HBITMAP, HDC, HFONT, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, MonitorFromRect, OUT_TT_PRECIS, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE,
    SetForegroundWindow, SetWindowDisplayAffinity, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};
use windows::core::{BOOL, PCWSTR};

/// A null-terminated UTF-16 string.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 without the terminator (for `DrawTextW`).
pub fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `COLORREF` from an `0xRRGGBB` value.
pub const fn rgb(c: u32) -> COLORREF {
    COLORREF(((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF))
}

/// The module handle of this exe.
pub fn hinstance() -> windows::Win32::Foundation::HINSTANCE {
    // SAFETY: a null module name returns the handle of the current process image.
    unsafe { GetModuleHandleW(PCWSTR::null()).map(Into::into).unwrap_or_default() }
}

pub fn to_rect(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

pub fn to_win(r: &Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

/// Streamer mode: Foxy shows up in screen captures (also lets us screenshot him for checks).
pub fn show_in_capture() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("FOXY_SHOW_IN_CAPTURE").is_ok_and(|v| v.trim() == "1"))
}

/// Register a Foxy window to be hidden from screen capture while Foxy himself captures the screen, so the agent
/// never sees (or clicks) Foxy. At all other times the window shows up in the user's own screenshots and
/// recordings. With `FOXY_SHOW_IN_CAPTURE=1` Foxy is never hidden.
pub fn exclude_from_capture(hwnd: HWND) {
    if show_in_capture() {
        return;
    }
    foxy_core::capture_shield::register(shield_windows);
    if let Ok(mut list) = shielded().lock() {
        list.push(hwnd.0 as isize);
    }
}

fn shielded() -> &'static std::sync::Mutex<Vec<isize>> {
    static LIST: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
    &LIST
}

/// Windows the shield switched to "excluded from capture" and has not switched back yet.
fn excluded() -> &'static std::sync::Mutex<Vec<isize>> {
    static LIST: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
    &LIST
}

/// The capture hook: hide (or show again) the Foxy windows that are on screen. Hiding waits for the next composed
/// frame so the capture that follows can't catch Foxy mid-switch.
///
/// Only windows that are visible are switched. Switching the display affinity of a hidden window that has a DWM
/// border (Settings, the welcome window, the chat) made the compositor draw its empty rounded frame and a grey
/// backdrop on screen with no window behind them, left there until Foxy exited: the "empty frame and grey bar in
/// the middle of the screen while Foxy works" users saw. A hidden window is not in any capture anyway.
fn shield_windows(hide: bool) {
    let (Ok(mut list), Ok(mut done)) = (shielded().lock(), excluded().lock()) else { return };
    // SAFETY: IsWindow accepts any handle.
    list.retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut c_void))) }.as_bool());
    if hide {
        for &h in list.iter() {
            let hwnd = HWND(h as *mut c_void);
            // SAFETY: plain query, then our own window's affinity; failure only means it stays as it was.
            if unsafe { IsWindowVisible(hwnd) }.as_bool() && unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) }.is_ok() {
                done.push(h);
            }
        }
        drop((list, done));
        // SAFETY: plain wait for the compositor's next frame.
        let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
    } else {
        // Every window switched off is switched back, visible or hidden by now, so none stays out of the user's
        // own screenshots.
        for h in done.drain(..) {
            // SAFETY: as above.
            if unsafe { IsWindow(Some(HWND(h as *mut c_void))) }.as_bool() {
                let _ = unsafe { SetWindowDisplayAffinity(HWND(h as *mut c_void), WDA_NONE) };
            }
        }
    }
}

/// A monitor: its handle, work area (never covers the taskbar) and effective DPI.
#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub handle: HMONITOR,
    pub work: Rect,
    pub dpi: u32,
}

impl Monitor {
    fn from_handle(handle: HMONITOR) -> Monitor {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: mi is a properly sized MONITORINFO.
        let ok = unsafe { GetMonitorInfoW(handle, &mut mi) }.as_bool();
        let work = if ok { to_rect(&mi.rcWork) } else { Rect::new(0, 0, 1920, 1040) };
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: out-pointers are valid locals.
        if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
            dx = 96;
        }
        Monitor { handle, work, dpi: dx.max(96) }
    }

    /// The monitor that holds most of `r`.
    pub fn of_rect(r: &Rect) -> Monitor {
        let wr = to_win(r);
        // SAFETY: wr is a valid RECT; NEAREST always returns a monitor.
        Monitor::from_handle(unsafe { MonitorFromRect(&wr, MONITOR_DEFAULTTONEAREST) })
    }

    pub fn of_point(x: i32, y: i32) -> Monitor {
        // SAFETY: NEAREST always returns a monitor.
        Monitor::from_handle(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) })
    }

    /// The monitor under the mouse cursor.
    pub fn at_cursor() -> Monitor {
        let (x, y) = cursor_pos();
        Monitor::of_point(x, y)
    }

}

/// DIP → physical pixels at `dpi`.
pub fn scale(dip: f64, dpi: u32) -> i32 {
    (dip * dpi as f64 / 96.0).round() as i32
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: p is a valid out-pointer.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn dwm_set<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: &T) {
    // SAFETY: value points to a T of the size passed; unsupported attributes just fail (older Windows).
    let _ = unsafe { DwmSetWindowAttribute(hwnd, attr, value as *const T as *const _, size_of::<T>() as u32) };
}

/// Windows 11 rounded corners.
pub fn dwm_round(hwnd: HWND, small: bool) {
    // DWMWCP_ROUND = 2, DWMWCP_ROUNDSMALL = 3.
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWM_WINDOW_CORNER_PREFERENCE(if small { 3 } else { 2 }));
}

/// For per-pixel-alpha layered windows: no DWM corners and no DWM border, so the only visible shape is the
/// one we paint (otherwise Windows 11 draws a second rounded frame around the whole window).
pub fn dwm_plain(hwnd: HWND) {
    // DWMWCP_DONOTROUND = 1; DWMWA_COLOR_NONE = 0xFFFFFFFE.
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWM_WINDOW_CORNER_PREFERENCE(1));
    dwm_set(hwnd, DWMWA_BORDER_COLOR, &COLORREF(0xFFFF_FFFE));
}

/// Dark title-bar / frame colours.
pub fn dwm_dark(hwnd: HWND, dark: bool) {
    dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL::from(dark));
}

/// The system backdrop material (2 = Mica, 3 = Acrylic/transient, 4 = Mica Alt).
pub fn dwm_backdrop(hwnd: HWND, kind: i32) {
    dwm_set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWM_SYSTEMBACKDROP_TYPE(kind));
}

/// The thin Windows 11 window border colour (`0xRRGGBB`).
pub fn dwm_border(hwnd: HWND, color: u32) {
    dwm_set(hwnd, DWMWA_BORDER_COLOR, &rgb(color));
}

/// True when apps use the light theme (HKCU ...\Themes\Personalize AppsUseLightTheme, default light).
pub fn apps_light_theme() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val = wide("AppsUseLightTheme");
    let mut data = 1u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: data/len describe a DWORD buffer; the strings are null-terminated.
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    err.is_err() || data != 0
}

/// The user is in a full-screen app, game or presentation: Foxy stays away.
pub fn user_is_busy() -> bool {
    // SAFETY: no arguments; failure means "not busy".
    match unsafe { SHQueryUserNotificationState() } {
        Ok(s) => s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE,
        Err(_) => false,
    }
}

pub fn foreground() -> HWND {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow() }
}

/// Tests and demos driven from a background shell: never inject the Alt tap below (it would reach whatever window
/// the user is in).
pub static NO_INJECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bring `hwnd` to the foreground and focus `focus`, working around the foreground lock when the request
/// did not come from user input (e.g. the app opened the popup).
pub fn force_foreground(hwnd: HWND, focus: Option<HWND>) {
    // SAFETY: all handles are windows this thread owns or the current foreground window; attaching input
    // queues is undone before returning.
    unsafe {
        if !SetForegroundWindow(hwnd).as_bool() {
            let fg = GetForegroundWindow();
            let fg_thread = GetWindowThreadProcessId(fg, None);
            let me = GetCurrentThreadId();
            // Never share input with a hung app (a frozen game): our own thread would wait on it.
            let hung = !fg.0.is_null() && windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow(fg).as_bool();
            let attached = !hung && fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(me, fg_thread, false);
            }
            if GetForegroundWindow() != hwnd && !NO_INJECT.load(std::sync::atomic::Ordering::Relaxed) {
                // Last resort: Windows lets the process that sent the latest input take the foreground. A tap of
                // Alt (tagged as Foxy's, so the take-over watch ignores it; Alt alone types nothing) unlocks it.
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_MENU,
                };
                let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: VK_MENU, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: foxy_core::INPUT_TAG },
                    },
                };
                SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(hwnd);
            }
        }
        let _ = SetFocus(Some(focus.unwrap_or(hwnd)));
    }
}

/// Give the foreground back to a window the user was in.
pub fn restore_foreground(hwnd: HWND) {
    // SAFETY: hwnd may be stale; IsWindow guards it.
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// The best UI face for the interface language: Segoe UI Variable on Windows 11 (Segoe UI before that) for Latin
/// and Cyrillic, Segoe UI for Arabic, and the Windows UI font made for Japanese, Korean or Chinese, which have
/// those glyphs (Segoe UI then falls back to them anyway, but with mismatched metrics).
pub fn ui_face() -> &'static str {
    use foxy_core::i18n::{self, Lang};
    static VARIABLE: OnceLock<bool> = OnceLock::new();
    static CJK: [OnceLock<&'static str>; 4] = [const { OnceLock::new() }; 4];
    let cjk = |k: usize, faces: [&'static str; 2]| *CJK[k].get_or_init(|| faces.into_iter().find(|f| face_exists(f)).unwrap_or("Segoe UI"));
    match i18n::current() {
        Lang::Ja => cjk(0, ["Yu Gothic UI", "Meiryo UI"]),
        Lang::Ko => cjk(1, ["Malgun Gothic", "Gulim"]),
        Lang::ZhCn => cjk(2, ["Microsoft YaHei UI", "Microsoft YaHei"]),
        Lang::ZhTw => cjk(3, ["Microsoft JhengHei UI", "Microsoft JhengHei"]),
        Lang::Ar => "Segoe UI",
        _ if *VARIABLE.get_or_init(|| face_exists("Segoe UI Variable Text")) => "Segoe UI Variable Text",
        _ => "Segoe UI",
    }
}

/// What the current fonts were made for: windows recreate their fonts when this changes (the language picks the
/// face, see [`ui_face`]).
pub fn font_key() -> foxy_core::i18n::Lang {
    foxy_core::i18n::current()
}

fn raw_font(face: &str, height: i32, weight: i32) -> HFONT {
    let w = wide(face);
    // SAFETY: w is null-terminated and outlives the call.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(w.as_ptr()),
        )
    }
}

/// An owned GDI font.
pub struct Font(pub HFONT);

impl Font {
    /// The UI sans face (Segoe UI Variable Text, else Segoe UI) at `px` DIP for `dpi`; weight 400 or 600.
    pub fn ui(px: f64, weight: i32, dpi: u32) -> Font {
        Font(raw_font(ui_face(), -scale(px, dpi), weight))
    }

    /// Foxy's serif "voice" (Georgia, else Cambria) at `px` DIP for `dpi`.
    pub fn serif(px: f64, weight: i32, dpi: u32) -> Font {
        Font(raw_font(serif_face(), -scale(px, dpi), weight))
    }

    /// Monospace for code (Cascadia Mono, else Consolas) at `px` DIP for `dpi`.
    pub fn mono(px: f64, dpi: u32) -> Font {
        static FACE: OnceLock<&'static str> = OnceLock::new();
        let face = FACE.get_or_init(|| if face_exists("Cascadia Mono") { "Cascadia Mono" } else { "Consolas" });
        Font(raw_font(face, -scale(px, dpi), 400))
    }

    /// The system icon font (Segoe Fluent Icons on Windows 11, Segoe MDL2 Assets before).
    pub fn icons(px: f64, dpi: u32) -> Font {
        Font(raw_font(icon_face(), -scale(px, dpi), 400))
    }
}

/// Segoe Fluent Icons, else Segoe MDL2 Assets (same code points for the glyphs Foxy uses).
pub fn icon_face() -> &'static str {
    static FACE: OnceLock<&'static str> = OnceLock::new();
    FACE.get_or_init(|| if face_exists("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" })
}

/// Foxy's own small UI state (window positions, where the fox sits) lives in HKCU\Software\Foxy. Never
/// secrets. A test copy (`FOXY_INSTANCE=<name>`: demos, stress runs) keeps its own under Software\Foxy\Test\<name>,
/// so it never moves the user's own windows or fox.
fn state_key() -> String {
    match std::env::var("FOXY_INSTANCE").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        Some(i) => format!("Software\\Foxy\\Test\\{i}"),
        None => "Software\\Foxy".into(),
    }
}

pub fn state_get(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = vec![0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buf is valid for `size` bytes; the strings are valid for the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &windows::core::HSTRING::from(state_key()),
            &windows::core::HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

pub fn state_set(name: &str, value: &str) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    let data = wide(value);
    // SAFETY: data is a null-terminated UTF-16 buffer valid for the call; the key is created if missing.
    let _ = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &windows::core::HSTRING::from(state_key()),
            &windows::core::HSTRING::from(name),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
    };
}

fn face_exists(want: &str) -> bool {
    // SAFETY: a temporary font selected into a temporary screen-compatible DC, all released.
    unsafe {
        let font = raw_font(want, -16, 400);
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, font.into());
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(dc, Some(&mut buf)).max(0) as usize;
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(font.into());
        String::from_utf16_lossy(&buf[..n.min(64)]).trim_end_matches('\0').eq_ignore_ascii_case(want)
    }
}

/// Georgia, else Cambria; the UI face for scripts they lack (Arabic, Japanese, Korean, Chinese).
pub fn serif_face() -> &'static str {
    use foxy_core::i18n::{self, Lang};
    static FACE: OnceLock<&'static str> = OnceLock::new();
    if matches!(i18n::current(), Lang::Ar | Lang::Ja | Lang::Ko | Lang::ZhCn | Lang::ZhTw) {
        return ui_face();
    }
    FACE.get_or_init(|| if face_exists("Georgia") { "Georgia" } else { "Cambria" })
}

impl Drop for Font {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: we own the font; callers deselect it before dropping.
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }
}

/// A top-down 32-bit DIB selected into a memory DC: draw pixels directly and GDI text into `dc`.
pub struct Dib {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Dib {
    pub fn new(w: i32, h: i32) -> Option<Dib> {
        let (w, h) = (w.max(1), h.max(1));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: standard DIB section creation; every handle is released in Drop or on the error path.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp.into());
            Some(Dib { dc, bmp, old, bits: bits as *mut u32, w, h })
        }
    }

    /// The pixels, premultiplied BGRA, row-major top-down.
    pub fn px(&mut self) -> &mut [u32] {
        // SAFETY: bits points to w*h u32s owned by the DIB section for as long as self lives; &mut self makes
        // the borrow exclusive. GDI only writes to it during calls we make on this thread.
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    /// Push the pixels to a layered window at screen position (x, y) with an overall opacity.
    pub fn present(&self, hwnd: HWND, x: i32, y: i32, opacity: u8) -> bool {
        let blend = BlendFn::new(opacity);
        let pos = POINT { x, y };
        let size = SIZE { cx: self.w, cy: self.h };
        let src = POINT::default();
        // SAFETY: all pointers are to locals; the DIB is selected into self.dc.
        unsafe {
            let screen = GetDC(None);
            let r = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&pos),
                Some(&size),
                Some(self.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend.0),
                ULW_ALPHA,
            );
            ReleaseDC(None, screen);
            r.is_ok()
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: restores the DC's original bitmap, then frees what we created.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct BlendFn(BLENDFUNCTION);

impl BlendFn {
    fn new(opacity: u8) -> BlendFn {
        BlendFn(BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        })
    }
}

/// Pages Foxy may open in the browser: `https://` anywhere, `http://` only on this PC.
pub fn openable(url: &str) -> bool {
    let u = url.trim();
    let no_space = !u.chars().any(|c| c.is_whitespace() || c.is_control());
    no_space && (u.starts_with("https://") || (u.starts_with("http://") && foxy_core::providers::is_local(u)))
}

/// Open `url` in the default browser. The shell call runs on a thread of its own: it may run a nested message
/// loop (COM, DDE), and a window whose state is busy would then get its paints while it cannot draw them.
/// Returns false for a page Foxy doesn't open (see [`openable`]).
pub fn open_url(url: &str) -> bool {
    if !openable(url) {
        return false;
    }
    let url = url.trim().to_string();
    std::thread::Builder::new().name("foxy-open-url".into()).spawn(move || shell_open(&url)).is_ok()
}

fn shell_open(url: &str) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
    let (verb, target) = (wide("open"), wide(url.trim()));
    // SAFETY: ShellExecute wants COM on the calling thread (undone only if this call set it up); the strings are
    // null-terminated and valid for the call; no parent window.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let h = ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        if com {
            CoUninitialize();
        }
        // ShellExecute reports success with a value above 32.
        h.0 as isize > 32
    }
}

/// Keep `hwnd` above other windows (true), or let the browser come in front of it while the user signs in or
/// fetches a key (false).
pub fn set_topmost(hwnd: HWND, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
    // SAFETY: our own window; only its z-order changes.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Get WM_CLIPBOARDUPDATE on `hwnd` (true) or stop (false).
pub fn listen_clipboard(hwnd: HWND, on: bool) {
    use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
    // SAFETY: our own window; removing a listener that isn't there just fails.
    unsafe {
        let _ = if on { AddClipboardFormatListener(hwnd) } else { RemoveClipboardFormatListener(hwnd) };
    }
}

/// Put `text` on the clipboard (as Unicode text). False if the clipboard was busy.
pub fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let w = wide(text);
    // SAFETY: the clipboard is opened and closed here; the global block is sized for w, filled while locked, and
    // owned by the clipboard once SetClipboardData succeeds (freed here otherwise).
    unsafe {
        // Another app may hold the clipboard for a moment.
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(Some(hwnd)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return false;
        }
        let ok = (|| -> Option<()> {
            EmptyClipboard().ok()?;
            let g: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2).ok()?;
            let p = GlobalLock(g) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(g));
                return None;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(g);
            if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(g.0))).is_err() {
                let _ = GlobalFree(Some(g));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// The clipboard's text, if it holds text (at most 4 KB are read: keys are short).
pub fn clipboard_text(hwnd: HWND) -> Option<String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    // SAFETY: the clipboard is opened and closed here; the locked memory is read only within its size and
    // unlocked before the clipboard is closed.
    unsafe {
        IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).ok()?;
        OpenClipboard(Some(hwnd)).ok()?;
        let read = || -> Option<String> {
            let h: HANDLE = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = (GlobalSize(g) / 2).min(2048);
            let s = std::slice::from_raw_parts(p, max);
            let len = s.iter().position(|&c| c == 0).unwrap_or(max);
            let text = String::from_utf16_lossy(&s[..len]);
            let _ = GlobalUnlock(g);
            Some(text)
        };
        let text = read();
        let _ = CloseClipboard();
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetPixel, UpdateWindow};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WINDOW_STYLE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::w;

    /// The screen pixel at (x, y) as a normal screen capture sees it.
    fn pixel(x: i32, y: i32) -> u32 {
        // SAFETY: the screen DC is released right after one read.
        unsafe {
            let dc = GetDC(None);
            let c = GetPixel(dc, x, y).0;
            ReleaseDC(None, dc);
            c
        }
    }

    fn pump() {
        // SAFETY: drains this thread's own message queue.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
    }

    /// Shows a small box on the real screen: user captures must see it, Foxy's own captures must not.
    /// Run with `cargo test -p foxy-face shield -- --ignored` (it briefly draws on the desktop).
    #[test]
    #[ignore = "draws a window on the real desktop"]
    fn foxy_hides_only_from_its_own_captures() {
        let (x, y) = (40, 40);
        let background = pixel(x, y);
        // SAFETY: a plain STATIC control used as a filled box, destroyed at the end.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_VISIBLE | WINDOW_STYLE(0x0004), // SS_BLACKRECT
                x - 20,
                y - 20,
                40,
                40,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        // SAFETY: our own window.
        let _ = unsafe { UpdateWindow(hwnd) };
        pump();
        exclude_from_capture(hwnd);
        pump();
        let seen_by_user = pixel(x, y);
        let seen_by_foxy = {
            let _shield = foxy_core::capture_shield::raise();
            pixel(x, y)
        };
        pump();
        let seen_after = pixel(x, y);
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
        assert_ne!(seen_by_user, background, "user screenshots show Foxy's windows");
        assert_eq!(seen_by_foxy, background, "Foxy's own capture does not see them");
        assert_eq!(seen_after, seen_by_user, "visible to the user again after Foxy's capture");
    }
}

#[cfg(test)]
mod url_tests {
    use super::openable;

    #[test]
    fn only_safe_pages_open() {
        assert!(openable("https://openrouter.ai/keys"));
        assert!(openable("http://localhost:4312/x"));
        assert!(!openable("http://example.com"));
        assert!(!openable("file:///C:/Windows/system32/calc.exe"));
        assert!(!openable("https://a.com/ x"));
        assert!(!openable("calc.exe"));
    }
}

/// A message time in the user's own format: "14:05" today, "18/12/2026 14:05" before.
pub fn clock(at: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let local = |secs: u64| -> Option<SYSTEMTIME> {
        let ft = (secs + 11_644_473_600) * 10_000_000;
        let ft = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
        let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        // SAFETY: valid in and out pointers to locals.
        unsafe {
            FileTimeToSystemTime(&ft, &mut utc).ok()?;
            SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).ok()?;
        }
        Some(loc)
    };
    let Some(st) = local(at) else { return String::new() };
    let mut buf = [0u16; 64];
    // SAFETY: the user's default locale; buffers are local.
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&st), PCWSTR::null(), Some(&mut buf)) };
    let time = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
    let today = local(crate::chatlog::now()).is_some_and(|n| (n.wYear, n.wMonth, n.wDay) == (st.wYear, st.wMonth, st.wDay));
    if today {
        return time;
    }
    let mut dbuf = [0u16; 64];
    // SAFETY: as above.
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&st), PCWSTR::null(), Some(&mut dbuf), PCWSTR::null()) };
    format!("{} {time}", String::from_utf16_lossy(&dbuf[..(n.max(1) - 1) as usize]))
}
