//! Small Win32 helpers shared by every Foxy window: classes, monitors and DPI, DWM attributes, fonts,
//! foreground handling and a 32-bit DIB for layered windows.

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
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, SW_RESTORE,
    SetForegroundWindow, SetWindowDisplayAffinity, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE,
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

/// Hide a Foxy window from screen capture, so the agent never sees (or clicks) Foxy himself.
pub fn exclude_from_capture(hwnd: HWND) {
    if !show_in_capture() {
        // SAFETY: plain call on a window this thread owns; failure only means Foxy stays visible to captures.
        let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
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
            let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(me, fg_thread, false);
            }
            if GetForegroundWindow() != hwnd {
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

/// The best UI face available: Segoe UI Variable on Windows 11, Segoe UI before that.
pub fn ui_face() -> &'static str {
    static FACE: OnceLock<&'static str> = OnceLock::new();
    FACE.get_or_init(|| if face_exists("Segoe UI Variable Text") { "Segoe UI Variable Text" } else { "Segoe UI" })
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

/// Foxy's own small UI state (window positions) lives in HKCU\Software\Foxy. Never secrets.
const STATE_KEY: &str = "Software\\Foxy";

pub fn state_get(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = vec![0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buf is valid for `size` bytes; the strings are valid for the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &windows::core::HSTRING::from(STATE_KEY),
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
            &windows::core::HSTRING::from(STATE_KEY),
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

/// Georgia, else Cambria.
pub fn serif_face() -> &'static str {
    static FACE: OnceLock<&'static str> = OnceLock::new();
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
