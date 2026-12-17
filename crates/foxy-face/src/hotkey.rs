//! The global hotkey: tap to type, hold to talk.
//!
//! `RegisterHotKey(Win+Shift+F)` (falls back to Ctrl+Alt+F if taken). On `WM_HOTKEY` the key is polled every
//! 25 ms: released before 350 ms is a tap (quick bar; a second tap soon after opens the full chat; a later tap
//! closes it); held longer starts push-to-talk.

use std::cell::Cell;
use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::{FaceEvent, popup, ui};

const ID: i32 = 0xF0C5;
const HOLD_MS: u128 = 350;
const POLL_MS: u32 = 25;

thread_local! {
    static DOWN_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static HOLDING: Cell<bool> = const { Cell::new(false) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
    /// The virtual key of the registered hotkey (polled to tell a tap from a hold).
    static KEY: Cell<u32> = const { Cell::new(b'F' as u32) };
}

/// Parse a shortcut such as "Ctrl+Alt+F", "Win+Shift+Space" or "ctrl + alt + f1". At least one of Ctrl, Alt
/// or Win is required, so a plain key can never be stolen from every app.
pub fn parse(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()).filter(|p| !p.is_empty()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" | "meta" | "super" => mods |= MOD_WIN,
            k if key.is_none() => key = Some(vk(k)?),
            _ => return None,
        }
    }
    let strong = (mods.0 & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_WIN.0)) != 0;
    if strong { key.map(|k| (mods, k)) } else { None }
}

fn vk(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return Some(b[0].to_ascii_uppercase() as u32);
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0x70 + n - 1);
    }
    Some(match name {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "backquote" | "`" => 0xC0,
        "pause" => 0x13,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        _ => return None,
    })
}

/// The label shown to the user for a parsed shortcut, e.g. "Ctrl+Alt+F".
pub fn label(mods: HOT_KEY_MODIFIERS, key: u32) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (m, n) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if mods.0 & m.0 != 0 {
            parts.push(n.into());
        }
    }
    parts.push(match key {
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0xC0 => "`".into(),
        0x13 => "Pause".into(),
        0x2D => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        k => char::from_u32(k).map(String::from).unwrap_or_default(),
    });
    parts.join("+")
}

static LABEL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// The label of the hotkey registered right now ("" if none), readable from any thread.
pub fn current_label() -> String {
    LABEL.lock().map(|l| l.clone()).unwrap_or_default()
}

fn try_register(hwnd: HWND, mods: HOT_KEY_MODIFIERS, key: u32) -> bool {
    // SAFETY: registering a hotkey for our own window.
    let ok = unsafe { RegisterHotKey(Some(hwnd), ID, mods | MOD_NOREPEAT, key) }.is_ok();
    if ok {
        REGISTERED.with(|r| r.set(true));
        KEY.with(|k| k.set(key));
        if let Ok(mut l) = LABEL.lock() {
            *l = label(mods, key);
        }
    }
    ok
}

/// Change the hotkey at run time (Settings). On failure the previous hotkey stays registered.
pub fn set(hwnd: HWND, spec: &str) -> Result<String, String> {
    let (mods, key) = parse(spec).ok_or_else(|| format!("\"{spec}\" is not a valid shortcut (use Ctrl, Alt or Win + a key)"))?;
    let old = KEY.with(Cell::get);
    let had = REGISTERED.with(Cell::get);
    unregister(hwnd);
    if try_register(hwnd, mods, key) {
        Ok(label(mods, key))
    } else {
        // Put the old one back (its modifiers are re-read from the saved spec or the defaults).
        if had {
            let _ = register_saved_or_default(hwnd, old);
        }
        Err(format!("{} is already used by another app", label(mods, key)))
    }
}

fn register_saved_or_default(hwnd: HWND, _old: u32) -> String {
    register(hwnd)
}

/// Register the hotkey on `hwnd`: the user's FOXY_HOTKEY if set and free, else Win+Shift+F, else Ctrl+Alt+F.
/// Returns its label, or "" if none could be registered.
pub fn register(hwnd: HWND) -> String {
    let saved = std::env::var("FOXY_HOTKEY").ok().and_then(|s| parse(&s));
    let tries = saved.into_iter().chain([(MOD_WIN | MOD_SHIFT, b'F' as u32), (MOD_CONTROL | MOD_ALT, b'F' as u32)]);
    for (mods, key) in tries {
        if try_register(hwnd, mods, key) {
            return label(mods, key);
        }
    }
    eprintln!("foxy-face: could not register a hotkey (the saved one, Win+Shift+F and Ctrl+Alt+F are taken)");
    String::new()
}

pub fn unregister(hwnd: HWND) {
    if REGISTERED.with(|r| r.replace(false)) {
        // SAFETY: our own registration.
        let _ = unsafe { UnregisterHotKey(Some(hwnd), ID) };
    }
}

/// WM_HOTKEY: start watching the key.
pub fn pressed(hwnd: HWND) {
    if DOWN_AT.with(Cell::get).is_some() {
        return;
    }
    DOWN_AT.with(|d| d.set(Some(Instant::now())));
    HOLDING.with(|h| h.set(false));
    // SAFETY: timer on our own window.
    unsafe { SetTimer(Some(hwnd), ui::TIMER_HOTKEY, POLL_MS, None) };
}

/// Timer tick while the key is down.
pub fn poll(hwnd: HWND) {
    let Some(t0) = DOWN_AT.with(Cell::get) else {
        // SAFETY: our own timer.
        let _ = unsafe { KillTimer(Some(hwnd), ui::TIMER_HOTKEY) };
        return;
    };
    // SAFETY: plain key-state query.
    let down = unsafe { GetAsyncKeyState(KEY.with(Cell::get) as i32) } < 0;
    let held = t0.elapsed().as_millis();
    let holding = HOLDING.with(Cell::get);
    if down && !holding && held >= HOLD_MS {
        HOLDING.with(|h| h.set(true));
        ui::emit(FaceEvent::HoldStart);
        popup::show(true);
        return;
    }
    if !down {
        DOWN_AT.with(|d| d.set(None));
        // SAFETY: our own timer.
        let _ = unsafe { KillTimer(Some(hwnd), ui::TIMER_HOTKEY) };
        if holding {
            ui::emit(FaceEvent::HoldEnd);
            popup::set_listening(false);
        } else {
            ui::emit(FaceEvent::HotkeyTap);
            popup::on_tap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_labels_shortcuts() {
        let (m, k) = parse("ctrl + alt + f").unwrap();
        assert_eq!(label(m, k), "Ctrl+Alt+F");
        let (m, k) = parse("Win+Shift+Space").unwrap();
        assert_eq!(label(m, k), "Shift+Win+Space");
        assert_eq!(label(parse("Alt+F1").unwrap().0, parse("Alt+F1").unwrap().1), "Alt+F1");
        assert!(parse("Shift+F").is_none(), "needs Ctrl, Alt or Win");
        assert!(parse("F").is_none());
        assert!(parse("Ctrl+Alt+Nope").is_none());
        assert!(parse("Ctrl+A+B").is_none());
    }
}
