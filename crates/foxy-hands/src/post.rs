//! Acting on a window in the background, without the mouse or the foreground: messages sent or posted straight
//! to one of its controls. Classic Win32 controls (edit boxes, lists, trees, dialog buttons) handle these
//! messages exactly like real input, so the user's mouse, keyboard and window in front stay untouched.
//!
//! Callers verify the effect (text length, screen change) and fall back to borrowing the real input.

use std::ffi::c_void;
use std::time::Duration;

use anyhow::{Result, bail};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW};
use windows::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx, GA_ROOT,
    GUITHREADINFO, GWL_STYLE, GetAncestor, GetClassNameW, GetGUIThreadInfo, GetWindowLongPtrW, GetWindowThreadProcessId,
    PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXTLENGTH, WM_KEYDOWN, WM_KEYUP, WM_MOUSEWHEEL,
};

/// Edit control messages (winuser.h), the same for edit and rich-edit controls.
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
/// Edit styles (winuser.h).
const ES_MULTILINE: isize = 0x0004;
const ES_READONLY: isize = 0x0800;
/// How long a message sent to another app may take before Foxy gives up on it.
const SEND_TIMEOUT_MS: u32 = 2000;
const VK_RETURN: u16 = 0x0D;

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

/// The control that has the keyboard focus inside top-level window `top` (each app thread keeps its own focus,
/// also while it is in the background). None when the focus is not in `top` or the thread can't tell.
pub fn focused_control(top: isize) -> Option<isize> {
    // SAFETY: plain queries; the struct is sized as the API requires.
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd(top), None);
        if thread == 0 {
            return None;
        }
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        let focus = info.hwndFocus;
        (!focus.is_invalid() && GetAncestor(focus, GA_ROOT) == hwnd(top)).then_some(focus.0 as isize)
    }
}

/// A window's class name ("Edit", "RichEdit20W", "Chrome_WidgetWin_1"…).
pub fn class_of(h: isize) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buf is a valid writable slice; any handle value is accepted.
    let n = unsafe { GetClassNameW(hwnd(h), &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// Classic edit and rich-edit controls: they take text with `EM_REPLACESEL`, at the caret, without focus.
pub fn is_text_control(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    // WinForms wraps the same controls: "WindowsForms10.EDIT.app.0.…", "WindowsForms10.RichEdit20W.app.…".
    let c = c.strip_prefix("windowsforms10.").map_or(c.as_str(), |rest| rest.split('.').next().unwrap_or(""));
    c == "edit" || c.starts_with("richedit")
}

/// Classic controls that handle a posted WM_KEYDOWN like a real key press.
pub fn takes_posted_keys(class: &str) -> bool {
    is_text_control(class)
        || ["SysListView32", "SysTreeView32", "ListBox", "ComboBox", "ComboLBox", "Button", "SysTabControl32", "msctls_trackbar32"]
            .iter()
            .any(|c| c.eq_ignore_ascii_case(class))
}

/// What to put into a field for `text`, and whether Enter follows: a multi-line box takes the text as it is
/// (Windows line endings); a one-line box takes text with at most one final "\n", which presses Enter (that
/// submits, as typing would). None when a one-line box would need a newline in the middle.
pub(crate) fn plan_text(text: &str, multiline: bool) -> Option<(String, bool)> {
    if multiline {
        return Some((crate::typing::to_crlf(text), false));
    }
    let (body, enter) = match text.strip_suffix('\n') {
        Some(head) => (head.strip_suffix('\r').unwrap_or(head), true),
        None => (text, false),
    };
    (!body.contains(['\n', '\r'])).then(|| (body.to_string(), enter))
}

fn send(h: isize, msg: u32, wp: usize, lp: isize) -> Result<usize> {
    let mut result = 0usize;
    // SAFETY: the caller passes parameters valid for `msg`; the timeout bounds the wait on a hung app.
    let ok = unsafe { SendMessageTimeoutW(hwnd(h), msg, WPARAM(wp), LPARAM(lp), SMTO_ABORTIFHUNG, SEND_TIMEOUT_MS, Some(&mut result)) };
    if ok.0 == 0 {
        bail!("the app did not answer (it may be busy or running as administrator)");
    }
    Ok(result)
}

/// Inserts `text` into a classic edit control in the background with `EM_REPLACESEL` (undoable, like typing):
/// at the control's caret, or at the end with `at_end`. A trailing "\n" in a one-line box then presses Enter.
/// Fails without changing anything for read-only boxes and for newlines a one-line box can't hold, and fails when
/// the control's text did not change (the caller then types another way).
pub fn insert_text(control: isize, text: &str, at_end: bool) -> Result<()> {
    // SAFETY: reading a window's style accepts any handle value.
    let style = unsafe { GetWindowLongPtrW(hwnd(control), GWL_STYLE) };
    if style & ES_READONLY != 0 {
        bail!("the field is read-only");
    }
    let Some((body, enter)) = plan_text(text, style & ES_MULTILINE != 0) else {
        bail!("a one-line field can't take a line break in the middle")
    };
    if !body.is_empty() {
        let before = (send(control, WM_GETTEXTLENGTH, 0, 0)?, send(control, EM_GETSEL, 0, 0)?);
        if at_end {
            let end = before.0.min(i32::MAX as usize);
            send(control, EM_SETSEL, end, end as isize)?;
        }
        let wide: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
        // Windows copies the string into the other process for EM_REPLACESEL; `wide` outlives the call.
        send(control, EM_REPLACESEL, 1, wide.as_ptr() as isize)?;
        let after = (send(control, WM_GETTEXTLENGTH, 0, 0)?, send(control, EM_GETSEL, 0, 0)?);
        if after == before {
            bail!("the field did not take the text");
        }
    }
    if enter {
        post_keys(control, &[(VK_RETURN, false)])?;
    }
    Ok(())
}

/// Posts key presses (down and up) to a control, one after another. Only for keys without modifiers: a posted
/// key can't hold Ctrl or Alt.
pub fn post_keys(control: isize, keys: &[(u16, bool)]) -> Result<()> {
    for (i, &(vk, ext)) in keys.iter().enumerate() {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(25));
        }
        let (down, up) = key_lparams(vk, ext);
        // SAFETY: posting to a window accepts any handle value; plain integer parameters.
        unsafe {
            PostMessageW(Some(hwnd(control)), WM_KEYDOWN, WPARAM(vk as usize), LPARAM(down))?;
            std::thread::sleep(Duration::from_millis(5));
            PostMessageW(Some(hwnd(control)), WM_KEYUP, WPARAM(vk as usize), LPARAM(up))?;
        }
    }
    Ok(())
}

/// The lParam of WM_KEYDOWN and WM_KEYUP for a key: repeat count 1, scan code, extended flag; key-up adds the
/// previous-state and transition bits.
pub(crate) fn key_lparams(vk: u16, ext: bool) -> (isize, isize) {
    // SAFETY: MapVirtualKeyW only reads the keyboard layout.
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as isize & 0xFF;
    let down = 1 | (scan << 16) | if ext { 1 << 24 } else { 0 };
    (down, down | 0xC000_0000u32 as i32 as isize)
}

/// The deepest visible child of `top` at screen point (x, y), or `top` itself.
pub fn control_at(top: isize, x: i32, y: i32) -> isize {
    let mut parent = hwnd(top);
    for _ in 0..16 {
        let mut pt = POINT { x, y };
        // SAFETY: plain window-manager queries on any handle value; pt is a valid in/out pointer.
        let child = unsafe {
            if !ScreenToClient(parent, &mut pt).as_bool() {
                break;
            }
            ChildWindowFromPointEx(parent, pt, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT)
        };
        if child.is_invalid() || child == parent {
            break;
        }
        parent = child;
    }
    parent.0 as isize
}

/// Posts `notches` wheel turns (positive scrolls down) to the control of `top` under (x, y). Returns the control.
pub fn post_wheel(top: isize, x: i32, y: i32, notches: i32) -> Result<isize> {
    let target = control_at(top, x, y);
    let delta: i16 = if notches > 0 { -120 } else { 120 };
    let wp = (delta as u16 as usize) << 16;
    let lp = ((y as i16 as u16 as isize) << 16) | (x as i16 as u16 as isize);
    for i in 0..notches.unsigned_abs() {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(30));
        }
        // SAFETY: posting plain integers to a window.
        unsafe { PostMessageW(Some(hwnd(target)), WM_MOUSEWHEEL, WPARAM(wp), LPARAM(lp))? };
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_plans_for_one_and_many_lines() {
        assert_eq!(plan_text("hello", false), Some(("hello".into(), false)));
        assert_eq!(plan_text("C:\\note.txt\n", false), Some(("C:\\note.txt".into(), true)), "a final newline presses Enter");
        assert_eq!(plan_text("a\r\n", false), Some(("a".into(), true)));
        assert_eq!(plan_text("a\nb", false), None, "no line break inside a one-line box");
        assert_eq!(plan_text("a\nb\n", true), Some(("a\r\nb\r\n".into(), false)));
        assert_eq!(plan_text("\n", false), Some((String::new(), true)));
    }

    #[test]
    fn classic_controls_are_recognised() {
        assert!(is_text_control("Edit") && is_text_control("RichEdit20W") && is_text_control("RICHEDIT50W"));
        assert!(is_text_control("RichEditD2DPT"));
        assert!(is_text_control("WindowsForms10.EDIT.app.0.141b42a_r9_ad1") && is_text_control("WindowsForms10.RichEdit20W.app.0.1"));
        assert!(!is_text_control("WindowsForms10.BUTTON.app.0.1"));
        assert!(!is_text_control("Chrome_RenderWidgetHostHWND"));
        assert!(takes_posted_keys("SysListView32") && takes_posted_keys("edit"));
        assert!(!takes_posted_keys("Windows.UI.Core.CoreWindow"));
    }

    #[test]
    fn key_lparams_carry_scan_code_and_transition_bits() {
        let (down, up) = key_lparams(0x0D, false);
        assert_eq!(down & 0xFFFF, 1);
        assert_eq!((down >> 16) & 0xFF, 0x1C, "Enter's scan code");
        assert_eq!(up as u32 & 0xC000_0000, 0xC000_0000);
        assert_eq!((key_lparams(0x2E, true).0 >> 24) & 1, 1, "Delete is an extended key");
    }

    #[test]
    fn nothing_to_find_in_a_missing_window() {
        assert_eq!(focused_control(0x1), None);
        assert_eq!(control_at(0x1, 5, 5), 0x1);
    }
}
