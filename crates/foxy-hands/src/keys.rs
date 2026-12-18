//! Key combos: "ctrl+shift+s", "alt+f4", "win+r", and space-separated sequences like "ctrl+l enter".

use std::ffi::c_void;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, anyhow, bail};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW;

use crate::input::{check, ensure_foreground, pause, send, vk_event};

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LWIN: u16 = 0x5B;
/// Pause between the events of one combo.
const KEY_GAP_MS: u64 = 12;
/// Pause between combos of a sequence.
const COMBO_GAP_MS: u64 = 60;

/// One key of a combo as written by the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    /// A virtual key, with the extended-key flag where Windows needs it.
    Vk { vk: u16, ext: bool },
    /// A character resolved through the current keyboard layout (punctuation).
    Char(char),
}

const fn vk(vk: u16) -> Key {
    Key::Vk { vk, ext: false }
}

const fn ext(vk: u16) -> Key {
    Key::Vk { vk, ext: true }
}

/// Presses key combos. Within a combo keys go down in order and come up in reverse; combos separated by
/// spaces run one after another. Examples: "ctrl+s", "ctrl+shift+esc", "alt+f4", "win+r", "ctrl+l enter".
/// Single characters are keys too ("*", "=", "/"), as are "plus", "minus", "asterisk", "slash", "equals" and the
/// keypad's "multiply", "divide", "add", "subtract". Anything else (e.g. text) fails before a key is sent with
/// "unknown key '…' — to type text use type_text".
///
/// Keys go to whatever window is in front. Prefer [`press_keys_into`] when the target window is known.
pub fn press_keys(combo: &str, cancel: &AtomicBool) -> Result<()> {
    press_keys_guarded(combo, cancel, None)
}

/// Like [`press_keys`], but only while the top-level window `hwnd` is in front: it fails before the first key
/// if it isn't, and stops (releasing held keys) as soon as another window takes the foreground.
pub fn press_keys_into(hwnd: isize, combo: &str, cancel: &AtomicBool) -> Result<()> {
    press_keys_guarded(combo, cancel, Some(HWND(hwnd as *mut c_void)))
}

pub(crate) fn press_keys_guarded(combo: &str, cancel: &AtomicBool, expected: Option<HWND>) -> Result<()> {
    // Parse and resolve everything first: a bad name later in the sequence must fail before any key is sent.
    let sequence: Vec<Vec<(u16, bool)>> = parse_sequence(combo)?.iter().map(|keys| resolve(keys)).collect::<Result<_>>()?;
    for (i, presses) in sequence.iter().enumerate() {
        if i > 0 {
            pause(COMBO_GAP_MS, cancel)?;
        }
        press_combo(presses, cancel, expected)?;
    }
    Ok(())
}

/// Holds one combo ("shift", "w", "ctrl+right", "space") down for `ms` milliseconds, then releases it: for games
/// (walk forward for a second) and apps that react to a held key. With `hwnd`, only while that window is in
/// front. Held keys are released even when cancelled.
pub fn hold_keys(hwnd: Option<isize>, combo: &str, ms: u64, cancel: &AtomicBool) -> Result<()> {
    let sequence = parse_sequence(combo)?;
    if sequence.len() != 1 {
        bail!("hold one combo at a time (e.g. \"shift\" or \"ctrl+right\"), not a sequence");
    }
    let presses = resolve(&sequence[0])?;
    let expected = hwnd.map(|h| HWND(h as *mut c_void));
    let mut down: Vec<(u16, bool)> = Vec::with_capacity(presses.len());
    let mut outcome = Ok(());
    for &(code, extended) in &presses {
        let step = check(cancel).and_then(|_| ensure_foreground(expected)).and_then(|_| send(&[vk_event(code, extended, false)]));
        if let Err(e) = step {
            outcome = Err(e);
            break;
        }
        down.push((code, extended));
        std::thread::sleep(std::time::Duration::from_millis(KEY_GAP_MS));
    }
    if outcome.is_ok() {
        outcome = pause(ms.clamp(1, 30_000), cancel);
    }
    release_all(&down);
    outcome
}

/// Releases every key in `down`, last first. A key-up that fails is skipped, never the ones after it: one lost
/// release must not leave Ctrl or Shift held for the user.
fn release_all(down: &[(u16, bool)]) {
    for &(code, extended) in down.iter().rev() {
        let _ = send(&[vk_event(code, extended, true)]);
        std::thread::sleep(std::time::Duration::from_millis(KEY_GAP_MS));
    }
}

/// Down in order, up in reverse. Keys already down are released even when cancelled midway.
fn press_combo(presses: &[(u16, bool)], cancel: &AtomicBool, expected: Option<HWND>) -> Result<()> {
    let mut down: Vec<(u16, bool)> = Vec::with_capacity(presses.len());
    let mut outcome = Ok(());
    for &(code, extended) in presses {
        let step = check(cancel)
            .and_then(|_| ensure_foreground(expected))
            .and_then(|_| send(&[vk_event(code, extended, false)]));
        if let Err(e) = step {
            outcome = Err(e);
            break;
        }
        down.push((code, extended));
        std::thread::sleep(std::time::Duration::from_millis(KEY_GAP_MS));
    }
    release_all(&down);
    outcome
}

/// Turns parsed keys into (virtual key, extended) presses, adding the modifiers a character needs
/// (e.g. shift for '?') unless the combo already holds them.
fn resolve(keys: &[Key]) -> Result<Vec<(u16, bool)>> {
    let mut out: Vec<(u16, bool)> = Vec::with_capacity(keys.len() + 2);
    for key in keys {
        match *key {
            Key::Vk { vk, ext } => out.push((vk, ext)),
            Key::Char(c) => {
                let (code, mods) = scan_char(c)?;
                for (bit, modifier) in [(1, VK_SHIFT), (2, VK_CONTROL), (4, VK_MENU)] {
                    if mods & bit != 0 && !out.iter().any(|&(v, _)| v == modifier) {
                        out.push((modifier, false));
                    }
                }
                out.push((code, false));
            }
        }
    }
    Ok(out)
}

/// The key and modifier bits (1 shift, 2 ctrl, 4 alt) that type `c` on the current layout.
fn scan_char(c: char) -> Result<(u16, u8)> {
    let mut units = [0u16; 2];
    if c.encode_utf16(&mut units).len() != 1 {
        bail!("there is no key for '{c}'");
    }
    // SAFETY: VkKeyScanW only reads the keyboard layout.
    let r = unsafe { VkKeyScanW(units[0]) };
    if r == -1 {
        bail!("there is no key for '{c}' on the current keyboard layout");
    }
    Ok(((r as u16) & 0xFF, ((r as u16) >> 8) as u8))
}

/// What a key sequence needs from Windows, for the shared cursor's routing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// Single keys without modifiers (enter, esc, tab, arrows, F5…): they can be posted straight to a classic
    /// control of a window in the background. The (virtual key, extended) of each, in order.
    Plain(Vec<(u16, bool)>),
    /// App shortcuts and layout characters (ctrl+s, alt+f4, '*'): real keys, with the target window in front.
    Shortcut,
    /// System-wide keys (win+…, ctrl+shift+esc, media and volume keys, print screen): real keys, but no window
    /// needs to be in front.
    Global,
}

/// Classifies a key sequence (see [`KeyKind`]). Fails like [`press_keys`] on unknown names.
pub fn key_kind(combo: &str) -> Result<KeyKind> {
    let sequence = parse_sequence(combo)?;
    let vks = |keys: &[Key]| keys.iter().filter_map(|k| if let Key::Vk { vk, .. } = k { Some(*vk) } else { None }).collect::<Vec<_>>();
    let global = sequence.iter().any(|keys| {
        let v = vks(keys);
        v.iter().any(|&k| matches!(k, VK_LWIN | 0x5C | 0x2C | 0xAD..=0xB3))
            || (v.contains(&VK_CONTROL) && v.contains(&VK_SHIFT) && v.contains(&0x1B))
            || (v.contains(&VK_CONTROL) && v.contains(&0x1B))
            || (v.contains(&VK_MENU) && v.contains(&0x09))
    });
    if global {
        return Ok(KeyKind::Global);
    }
    let mut plain = Vec::new();
    for keys in &sequence {
        match keys.as_slice() {
            [Key::Vk { vk, ext }] if postable(*vk) => plain.push((*vk, *ext)),
            _ => return Ok(KeyKind::Shortcut),
        }
    }
    Ok(KeyKind::Plain(plain))
}

/// Keys a classic control handles from a posted WM_KEYDOWN the same way as from the keyboard: editing and
/// navigation keys and the function keys (but not F10, which drives the menu bar through WM_SYSKEYDOWN).
fn postable(vk: u16) -> bool {
    matches!(vk, 0x08 | 0x09 | 0x0D | 0x1B | 0x20 | 0x21..=0x28 | 0x2D | 0x2E | 0x70..=0x78 | 0x7A..=0x87)
}

/// Splits "ctrl+l enter" into combos and parses each.
pub(crate) fn parse_sequence(s: &str) -> Result<Vec<Vec<Key>>> {
    let combos: Vec<Vec<Key>> = s.split_whitespace().map(parse_combo).collect::<Result<_>>()?;
    if combos.is_empty() {
        bail!("no keys given");
    }
    Ok(combos)
}

/// The error for a name that is not a key. The model sometimes sends text ("hello world", "1234*56enter") as
/// keys; point it at the right tool.
fn unknown_key(name: &str) -> anyhow::Error {
    anyhow!("unknown key '{name}' — to type text use type_text")
}

/// Parses one combo such as "ctrl+shift+s". A literal plus is written "plus" (or as the last key: "ctrl++").
pub(crate) fn parse_combo(combo: &str) -> Result<Vec<Key>> {
    let mut names: Vec<&str> = Vec::new();
    let mut rest = combo;
    if rest == "+" {
        names.push("+");
        rest = "";
    } else if let Some(head) = rest.strip_suffix("++") {
        names.push("+");
        rest = head;
    }
    let mut keys: Vec<Key> = Vec::new();
    if !rest.is_empty() {
        let parts: Vec<&str> = rest.split('+').collect();
        let alone = parts.len() == 1 && names.is_empty();
        for name in parts {
            if name.is_empty() {
                bail!("empty key name in \"{combo}\"");
            }
            // A digit pressed on its own means "type this digit": go through the layout, so AZERTY gets its
            // shift. In a shortcut ("ctrl+1") it stays the physical key, which is what shortcuts expect.
            let digit = name.chars().next().filter(|c| alone && name.len() == 1 && c.is_ascii_digit());
            keys.push(match digit {
                Some(c) => Key::Char(c),
                None => parse_key(name).ok_or_else(|| unknown_key(name))?,
            });
        }
    }
    for name in names {
        keys.push(parse_key(name).ok_or_else(|| unknown_key(name))?);
    }
    Ok(keys)
}

/// One key name (case-insensitive) or a single character.
pub(crate) fn parse_key(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    let key = match lower.as_str() {
        "ctrl" | "control" | "lctrl" => vk(VK_CONTROL),
        "shift" | "lshift" => vk(VK_SHIFT),
        "alt" | "lalt" => vk(VK_MENU),
        "win" | "windows" | "super" | "meta" | "cmd" | "lwin" => ext(VK_LWIN),
        "rwin" => ext(0x5C),
        "rctrl" => ext(0xA3),
        "ralt" | "altgr" => ext(0xA5),
        "rshift" => vk(0xA1),
        "enter" | "return" => vk(0x0D),
        "esc" | "escape" => vk(0x1B),
        "tab" => vk(0x09),
        "space" | "spacebar" => vk(0x20),
        "backspace" | "back" | "bksp" => vk(0x08),
        "delete" | "del" => ext(0x2E),
        "insert" | "ins" => ext(0x2D),
        "home" => ext(0x24),
        "end" => ext(0x23),
        "pageup" | "pgup" => ext(0x21),
        "pagedown" | "pgdn" => ext(0x22),
        "left" => ext(0x25),
        "up" => ext(0x26),
        "right" => ext(0x27),
        "down" => ext(0x28),
        "printscreen" | "prtsc" | "prtscn" | "print" => ext(0x2C),
        "capslock" => vk(0x14),
        "numlock" => ext(0x90),
        "scrolllock" => vk(0x91),
        "pause" | "break" => vk(0x13),
        "apps" | "menu" | "contextmenu" => ext(0x5D),
        "volumemute" | "mute" => ext(0xAD),
        "volumedown" => ext(0xAE),
        "volumeup" => ext(0xAF),
        "medianext" | "nexttrack" => ext(0xB0),
        "mediaprev" | "prevtrack" => ext(0xB1),
        "mediastop" => ext(0xB2),
        "playpause" | "mediaplaypause" => ext(0xB3),
        // Arithmetic and punctuation by name. "multiply"/"divide" (and "add"/"subtract") are the numeric
        // keypad keys, which every layout has and which need no shift; the others go through the layout.
        "plus" => Key::Char('+'),
        "minus" | "dash" | "hyphen" => Key::Char('-'),
        "asterisk" | "star" => Key::Char('*'),
        "slash" => Key::Char('/'),
        "backslash" => Key::Char('\\'),
        "equals" | "equal" => Key::Char('='),
        "period" | "dot" => Key::Char('.'),
        "comma" => Key::Char(','),
        "multiply" => vk(0x6A),
        "divide" => ext(0x6F),
        "add" => vk(0x6B),
        "subtract" => vk(0x6D),
        _ => return function_key(&lower).or_else(|| single_char(name)),
    };
    Some(key)
}

/// "f1" … "f24".
fn function_key(lower: &str) -> Option<Key> {
    let n: u16 = lower.strip_prefix('f')?.parse().ok()?;
    (1..=24).contains(&n).then(|| vk(0x70 + n - 1))
}

/// Letters and digits map to their layout-independent virtual keys; other characters go through the layout.
fn single_char(name: &str) -> Option<Key> {
    let mut chars = name.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c {
        'a'..='z' => vk(c.to_ascii_uppercase() as u16),
        'A'..='Z' | '0'..='9' => vk(c as u16),
        _ => Key::Char(c),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifier_combos() {
        assert_eq!(parse_combo("ctrl+shift+s").unwrap(), vec![vk(VK_CONTROL), vk(VK_SHIFT), vk(0x53)]);
        assert_eq!(parse_combo("Alt+F4").unwrap(), vec![vk(VK_MENU), vk(0x73)]);
        assert_eq!(parse_combo("win+r").unwrap(), vec![ext(VK_LWIN), vk(0x52)]);
        assert_eq!(parse_combo("control+0").unwrap(), vec![vk(VK_CONTROL), vk(0x30)]);
    }

    #[test]
    fn lone_digits_go_through_the_layout() {
        // On AZERTY the digit keys need shift; a lone "1" must type "1", not "&".
        assert_eq!(parse_combo("1").unwrap(), vec![Key::Char('1')]);
        assert_eq!(parse_combo("ctrl+1").unwrap(), vec![vk(VK_CONTROL), vk(0x31)]);
    }

    #[test]
    fn parses_sequences() {
        let seq = parse_sequence("ctrl+l  enter").unwrap();
        assert_eq!(seq, vec![vec![vk(VK_CONTROL), vk(0x4C)], vec![vk(0x0D)]]);
        assert!(parse_sequence("   ").is_err());
    }

    #[test]
    fn extended_keys_are_flagged() {
        for name in ["delete", "home", "end", "pgup", "pagedown", "left", "up", "right", "down", "insert", "win", "apps"] {
            assert!(matches!(parse_key(name), Some(Key::Vk { ext: true, .. })), "{name}");
        }
        for name in ["enter", "esc", "tab", "space", "backspace", "f5"] {
            assert!(matches!(parse_key(name), Some(Key::Vk { ext: false, .. })), "{name}");
        }
    }

    #[test]
    fn function_keys_and_limits() {
        assert_eq!(parse_key("f1"), Some(vk(0x70)));
        assert_eq!(parse_key("F24"), Some(vk(0x87)));
        assert_eq!(parse_key("f25"), None);
        assert_eq!(parse_key("f0"), None);
    }

    #[test]
    fn punctuation_and_plus() {
        assert_eq!(parse_key("/"), Some(Key::Char('/')));
        assert_eq!(parse_combo("ctrl++").unwrap(), vec![vk(VK_CONTROL), Key::Char('+')]);
        assert_eq!(parse_combo("ctrl+plus").unwrap(), vec![vk(VK_CONTROL), Key::Char('+')]);
        assert_eq!(parse_combo("+").unwrap(), vec![Key::Char('+')]);
    }

    #[test]
    fn unknown_names_are_reported() {
        let err = parse_combo("ctrl+foo").unwrap_err().to_string();
        assert_eq!(err, "unknown key 'foo' — to type text use type_text");
        assert!(parse_combo("ctrl+").is_err());
    }

    #[test]
    fn text_sent_as_keys_points_to_type_text() {
        let err = parse_sequence("1234*56enter").unwrap_err().to_string();
        assert_eq!(err, "unknown key '1234*56enter' — to type text use type_text");
        let err = parse_sequence("hello world").unwrap_err().to_string();
        assert_eq!(err, "unknown key 'hello' — to type text use type_text");
        // Nothing is pressed for a bad sequence: it fails while parsing, before any key.
        let flag = AtomicBool::new(false);
        let err = press_keys_into(0x1, "enter hello", &flag).unwrap_err().to_string();
        assert!(err.contains("unknown key 'hello'"), "{err}");
    }

    #[test]
    fn arithmetic_names_and_punctuation() {
        assert_eq!(parse_key("multiply"), Some(vk(0x6A)));
        assert_eq!(parse_key("Divide"), Some(ext(0x6F)));
        assert_eq!(parse_key("add"), Some(vk(0x6B)));
        assert_eq!(parse_key("subtract"), Some(vk(0x6D)));
        assert_eq!(parse_key("asterisk"), Some(Key::Char('*')));
        assert_eq!(parse_key("slash"), Some(Key::Char('/')));
        assert_eq!(parse_key("equals"), Some(Key::Char('=')));
        assert_eq!(parse_key("minus"), Some(Key::Char('-')));
        assert_eq!(parse_key("plus"), Some(Key::Char('+')));
        for c in ["*", "=", "/", "-", ".", ","] {
            assert_eq!(parse_combo(c).unwrap(), vec![Key::Char(c.chars().next().unwrap())], "{c}");
        }
        // A calculator sequence: "1 2 * 3 =" and "12 enter" style mistakes.
        let seq = parse_sequence("1 2 * 3 = enter").unwrap();
        assert_eq!(seq.len(), 6);
        assert_eq!(seq[2], vec![Key::Char('*')]);
        // Every character key resolves on the current layout (US/most layouts have all of these).
        for c in ['*', '=', '/', '-', '.', ',', '+'] {
            assert!(resolve(&[Key::Char(c)]).is_ok(), "{c}");
        }
    }

    #[test]
    fn key_kinds_route_the_shared_cursor() {
        assert_eq!(key_kind("enter").unwrap(), KeyKind::Plain(vec![(0x0D, false)]));
        assert_eq!(key_kind("down down enter").unwrap(), KeyKind::Plain(vec![(0x28, true), (0x28, true), (0x0D, false)]));
        assert_eq!(key_kind("f5 esc tab").unwrap(), KeyKind::Plain(vec![(0x74, false), (0x1B, false), (0x09, false)]));
        for shortcut in ["ctrl+s", "alt+f4", "ctrl+l enter", "shift+tab", "f10", "*", "1", "a"] {
            assert_eq!(key_kind(shortcut).unwrap(), KeyKind::Shortcut, "{shortcut}");
        }
        for global in ["win", "win+r", "ctrl+shift+esc", "volumeup", "playpause", "printscreen", "alt+tab", "ctrl+esc"] {
            assert_eq!(key_kind(global).unwrap(), KeyKind::Global, "{global}");
        }
        assert!(key_kind("hello").is_err());
    }

    #[test]
    fn resolve_adds_needed_shift_once() {
        // '?' needs shift on US and most layouts; a VkKeyScanW result decides it at run time.
        let (code, mods) = scan_char('?').unwrap();
        let presses = resolve(&[vk(VK_SHIFT), Key::Char('?')]).unwrap();
        assert_eq!(presses.iter().filter(|p| p.0 == VK_SHIFT).count(), 1);
        assert_eq!(presses.last(), Some(&(code, false)));
        let presses = resolve(&[Key::Char('?')]).unwrap();
        assert_eq!(presses.iter().any(|p| p.0 == VK_SHIFT), mods & 1 != 0);
    }
}
