//! The tray icon: Foxy's peeking head. Left click toggles the popup; right click opens Open / Settings… / Stop /
//! Quit. The tooltip names the hotkey, what tapping, double-tapping and holding it do, and the voice shortcut.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, HICON, MF_SEPARATOR, MF_STRING, PostMessageW,
    SM_CXSMICON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_CONTEXTMENU,
    WM_NULL,
};
use windows::core::PCWSTR;

use foxy_core::i18n::{Msg, t, tf};

use crate::hotkey::{self, Which};
use crate::{FaceEvent, assets, cursor, popup, ui, win};

const ID: u32 = 1;
/// NIN_SELECT | NINF_KEY: the icon was chosen with the keyboard.
const NIN_KEYSELECT: u32 = 0x401;
const CMD_OPEN: usize = 1;
const CMD_STOP: usize = 2;
const CMD_QUIT: usize = 3;
const CMD_SETTINGS: usize = 4;

struct Tray {
    icon: HICON,
    tip: String,
    hotkey: String,
    added: bool,
}

thread_local! {
    static STATE: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

fn data(hwnd: HWND, t: &Tray) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: ui::WM_FACE_TRAY,
        hIcon: t.icon,
        ..Default::default()
    };
    for (d, s) in nid.szTip.iter_mut().zip(t.tip.encode_utf16().take(127)) {
        *d = s;
    }
    nid
}

fn add(hwnd: HWND, t: &mut Tray) {
    let mut nid = data(hwnd, t);
    // SAFETY: nid is fully initialised for our window.
    unsafe {
        t.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

/// Add the tray icon (after the shortcuts are registered: its tooltip names them).
pub fn init(hwnd: HWND) {
    // SAFETY: plain queries.
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }.max(16);
    let icon = assets::icon(size)
        .and_then(|img| cursor::make_icon(&img, None))
        .unwrap_or_default();
    let (main, voice) = (hotkey::current_label(Which::Main), hotkey::current_label(Which::Voice));
    let mut t = Tray { icon, tip: tooltip(&main, &voice), hotkey: main, added: false };
    add(hwnd, &mut t);
    STATE.with(|s| *s.borrow_mut() = Some(t));
}

/// The tooltip: the hotkey and its three gestures, then the voice shortcut (Windows cuts tooltips at 127
/// characters).
fn tooltip(hotkey: &str, voice: &str) -> String {
    let mut tip = if hotkey.is_empty() { t(Msg::TrayClick).to_string() } else { tf(Msg::TrayTip, &[("key", &hotkey)]) };
    if !voice.is_empty() {
        tip.push_str(&tf(Msg::TrayVoice, &[("key", &voice)]));
    }
    // Windows cuts the tip at 127 UTF-16 units: never mid-character.
    while tip.encode_utf16().count() > 127 {
        tip.pop();
    }
    tip
}

/// A shortcut changed (Settings): update the tooltip and the menu.
pub fn refresh() {
    let (main, voice) = (hotkey::current_label(Which::Main), hotkey::current_label(Which::Voice));
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(t) = s.as_mut()
        {
            t.tip = tooltip(&main, &voice);
            t.hotkey = main;
            if t.added {
                let nid = data(ui::main_hwnd(), t);
                // SAFETY: nid is fully initialised for our own icon.
                let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
            }
        }
    });
}

/// Explorer restarted: put the icon back.
pub fn readd(hwnd: HWND) {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(t) = s.as_mut()
        {
            add(hwnd, t);
        }
    });
}

pub fn remove() {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(t) = s.take()
        {
            {
                let nid = data(ui::main_hwnd(), &t);
                // SAFETY: removing our own icon, then freeing its HICON.
                unsafe {
                    if t.added {
                        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                    }
                    if !t.icon.is_invalid() {
                        let _ = DestroyIcon(t.icon);
                    }
                }
            }
        }
    });
}

/// The tray callback (NOTIFYICON_VERSION_4: the event is in the low word of lParam).
///
/// Version 4 reports one click twice (WM_LBUTTONUP then NIN_SELECT; WM_RBUTTONUP then WM_CONTEXTMENU), so only
/// the semantic events act: reacting to both opened the popup and closed it again at once.
pub fn callback(hwnd: HWND, lp: LPARAM) {
    match (lp.0 & 0xFFFF) as u32 {
        windows::Win32::UI::Shell::NIN_SELECT | NIN_KEYSELECT => popup::toggle(),
        WM_CONTEXTMENU => menu(hwnd),
        _ => {}
    }
}

fn menu(hwnd: HWND) {
    let hotkey = STATE.with(|s| s.borrow().as_ref().map(|t| t.hotkey.clone())).unwrap_or_default();
    let open = if hotkey.is_empty() { t(Msg::TrayOpen).to_string() } else { format!("{}\t{hotkey}", t(Msg::TrayOpen)) };
    // SAFETY: a short-lived menu owned here; TrackPopupMenu needs our window in the foreground, and the
    // WM_NULL afterwards is the documented fix for menus that do not close.
    let cmd = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let o = win::wide(&open);
        let se = win::wide(t(Msg::TraySettings));
        let st = win::wide(t(Msg::Stop));
        let q = win::wide(t(Msg::TrayQuit));
        let _ = AppendMenuW(m, MF_STRING, CMD_OPEN, PCWSTR(o.as_ptr()));
        let _ = AppendMenuW(m, MF_STRING, CMD_SETTINGS, PCWSTR(se.as_ptr()));
        let _ = AppendMenuW(m, MF_STRING, CMD_STOP, PCWSTR(st.as_ptr()));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, CMD_QUIT, PCWSTR(q.as_ptr()));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, p.x, p.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        cmd.0 as usize
    };
    match cmd {
        CMD_OPEN => popup::show(false),
        CMD_SETTINGS => ui::emit(FaceEvent::OpenSettings),
        CMD_STOP => ui::emit(FaceEvent::StopRequested),
        CMD_QUIT => ui::quit(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_names_both_shortcuts_and_fits() {
        let tip = tooltip("Shift+Win+F", "Ctrl+Alt+Space");
        assert!(tip.contains("Shift+Win+F: tap") && tip.ends_with("Ctrl+Alt+Space = voice"), "{tip}");
        assert!(tip.encode_utf16().count() <= 127, "Windows cuts tooltips at 127 characters: {}", tip.len());
        assert_eq!(tooltip("", ""), "Foxy — click to chat");
        assert!(!tooltip("Ctrl+Alt+F", "").contains("voice"));
    }

    #[test]
    fn tooltip_fits_in_every_language() {
        use foxy_core::i18n::{Lang, fill, t_in};
        for l in Lang::ALL {
            let tip = fill(t_in(l, Msg::TrayTip), &[("key", &"Ctrl+Alt+Shift+F")]) + &fill(t_in(l, Msg::TrayVoice), &[("key", &"Ctrl+Alt+Space")]);
            assert!(tip.encode_utf16().count() <= 127, "{l:?}: {tip}");
            assert!(tip.contains("Ctrl+Alt+Shift+F") && tip.contains("Ctrl+Alt+Space"), "{l:?}");
        }
    }
}
