//! Typing text: Unicode key events paced by the target app, or a clipboard paste for long text.

use std::ffi::c_void;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_CHAR, MapVirtualKeyW, VkKeyScanW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};
use windows::core::w;

use crate::input::{FineTimer, check, ensure_foreground, foreground_root, key_input, pause, send, vk_event};
use crate::keys::press_keys_guarded;

/// Text longer than this is pasted (exact and fast) when the user's clipboard can be saved and restored exactly.
/// Otherwise it is typed, however long: the user's clipboard is never lost.
const PASTE_MIN: usize = 24;
/// How long the pasted text stays on the clipboard after Ctrl+V before the user's clipboard comes back. Slow
/// apps read the clipboard late; restoring too early would paste the user's old clipboard instead.
const RESTORE_AFTER_MS: u64 = 400;
/// Plain-text clipboard formats Foxy can restore exactly: CF_TEXT, CF_OEMTEXT, CF_UNICODETEXT, CF_LOCALE.
const TEXT_FORMATS: [u32; 4] = [1, 7, 13, 16];
/// Pause after each ordinary character.
const CHAR_DELAY_MS: u64 = 12;
/// How long a key is held, and how far shift leads and trails it, like a real keyboard.
const HOLD_MS: u64 = 3;
/// Unicode packets are read late by some apps (WinUI, TSF): give each one time to land.
const PACKET_DELAY_MS: u64 = 20;
/// Editors do extra work at word boundaries (spell check, autocorrect); a key that arrives during it can be
/// dropped or lose its shift (seen in Windows 11 Notepad). Pause after whitespace.
const BOUNDARY_DELAY_MS: u64 = 60;
const VK_RETURN: u16 = 0x0D;
const VK_TAB: u16 = 0x09;
const VK_SHIFT: u16 = 0x10;
const VK_CAPITAL: u16 = 0x14;

/// Types `text` into the focused control. `\n` presses Enter and `\t` presses Tab; any Unicode works, including
/// characters outside the BMP. Text over 24 characters is pasted when the clipboard is empty or holds only plain
/// text (saved first, restored 400 ms after Ctrl+V); when it holds anything else (an image, files, rich text) or
/// can't be opened, the text is typed instead, however long.
///
/// Characters on the current keyboard layout are typed as real key presses (shift included), read by apps the
/// way they read a keyboard; everything else (✓, emoji, AltGr and dead-key characters) is sent as a Unicode
/// packet (`KEYEVENTF_UNICODE`). After every character Foxy waits for the foreground app to take it
/// (`SendMessageTimeout(WM_NULL)`), so input never outruns a slow app.
///
/// The text goes to the window in front when the call starts; if another window comes to the front midway
/// (the user switched apps), typing stops with an error instead of following the focus. Prefer
/// [`type_text_into`] when the target window is known.
pub fn type_text(text: &str, cancel: &AtomicBool) -> Result<()> {
    type_guarded(text, cancel, foreground_root(), Typing::default()).map(|_| ())
}

/// Like [`type_text`], but only into the top-level window `hwnd`: it fails before the first key if that window
/// isn't in front, and stops as soon as another window takes the foreground.
pub fn type_text_into(hwnd: isize, text: &str, cancel: &AtomicBool) -> Result<()> {
    type_guarded(text, cancel, HWND(hwnd as *mut c_void), Typing::default()).map(|_| ())
}

/// Like [`type_text_into`]; with `paste`, any length of text goes through the clipboard (saved first and
/// restored after Ctrl+V) when the user's clipboard can be put back exactly. Returns true when the text was
/// pasted, false when it was typed (a clipboard with images, files or rich text is never borrowed).
pub fn type_text_into_with(hwnd: isize, text: &str, paste: bool, cancel: &AtomicBool) -> Result<bool> {
    type_guarded(text, cancel, HWND(hwnd as *mut c_void), Typing { paste, ..Typing::default() })
}

/// How [`type_resumable`] types.
#[derive(Clone, Copy, Debug, Default)]
pub struct Typing<'a> {
    /// Paste any length of text (when the clipboard can be put back exactly).
    pub paste: bool,
    /// Never paste, even long text (the clipboard is busy, or the app ignores pastes).
    pub no_paste: bool,
    /// Line breaks inside the text press Shift+Enter: a new line in chat apps and web editors, where Enter sends.
    pub shift_enter: bool,
    /// Tabs go in as the tab character, not the Tab key (which moves the focus in web pages and dialogs).
    pub tab_char: bool,
    /// Characters typed so far: typing starts after them and counts on, so an interrupted run resumes where it
    /// stopped instead of typing the start twice.
    pub done: Option<&'a std::sync::atomic::AtomicUsize>,
}

/// Like [`type_text_into_with`], with the options of [`Typing`]. Returns true when the text was pasted.
pub fn type_resumable(hwnd: isize, text: &str, how: Typing, cancel: &AtomicBool) -> Result<bool> {
    type_guarded(text, cancel, HWND(hwnd as *mut c_void), how)
}

fn type_guarded(text: &str, cancel: &AtomicBool, target: HWND, how: Typing) -> Result<bool> {
    use std::sync::atomic::Ordering::SeqCst;
    check(cancel)?;
    let expected = Some(target);
    ensure_foreground(expected)?;
    let skip = how.done.map_or(0, |d| d.load(SeqCst));
    let rest: String = text.chars().skip(skip).collect();
    let text = rest.as_str();
    if text.is_empty() {
        return Ok(false);
    }
    if !how.no_paste
        && (how.paste || text.chars().count() > PASTE_MIN)
        && let Some(saved) = save_plain_clipboard()
    {
        // A paste is one key press: all or nothing.
        paste(text, saved, cancel, expected)?;
        if let Some(d) = how.done {
            d.fetch_add(text.chars().count(), SeqCst);
        }
        return Ok(true);
    }
    let _timer = FineTimer::new();
    // With Caps Lock on, layout keys would come out in the wrong case: use packets only.
    let use_layout = !caps_lock_on();
    let count = |n: usize| {
        if let Some(d) = how.done {
            d.fetch_add(n, SeqCst);
        }
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        check(cancel)?;
        let delay = match c {
            '\r' if chars.peek() == Some(&'\n') => {
                count(1);
                continue; // "\r\n" is one Enter
            }
            '\r' | '\n' if how.shift_enter && chars.peek().is_some() => {
                // A new line, not "send": Shift+Enter (the last line break of the text still presses Enter).
                press(VK_RETURN, true, cancel, expected)?;
                BOUNDARY_DELAY_MS
            }
            '\r' | '\n' => {
                press(VK_RETURN, false, cancel, expected)?;
                BOUNDARY_DELAY_MS
            }
            '\t' if how.tab_char => {
                ensure_foreground(expected)?;
                send(&unicode_events(c))?;
                BOUNDARY_DELAY_MS
            }
            '\t' => {
                press(VK_TAB, false, cancel, expected)?;
                BOUNDARY_DELAY_MS
            }
            _ => match use_layout.then(|| layout_key(c)).flatten() {
                Some((vk, shift)) => {
                    press(vk, shift, cancel, expected)?;
                    if c.is_whitespace() { BOUNDARY_DELAY_MS } else { CHAR_DELAY_MS }
                }
                None => {
                    ensure_foreground(expected)?;
                    send(&unicode_events(c))?;
                    if c.is_whitespace() { BOUNDARY_DELAY_MS } else { PACKET_DELAY_MS }
                }
            },
        };
        // The character is in: count it before anything can stop the run.
        count(1);
        wait_for_foreground();
        pause(delay, cancel)?;
    }
    wait_for_foreground();
    Ok(false)
}

/// Types `text` as hardware scan codes (`KEYEVENTF_SCANCODE`), each key held ~35 ms: for games and canvases that
/// read the keyboard directly (DirectInput, raw input, key-state polling) and ignore Unicode packets and
/// `WM_CHAR`. Only characters on the current layout (shift included) and \n / \t; anything else fails before a
/// key is sent. With `hwnd`, only while that window is in front.
pub fn type_scancodes(hwnd: Option<isize>, text: &str, cancel: &AtomicBool) -> Result<()> {
    let mut keys: Vec<(u16, bool)> = Vec::with_capacity(text.len());
    for c in text.chars() {
        let (vk, shift) = match c {
            '\r' => continue,
            '\n' => (VK_RETURN, false),
            '\t' => (VK_TAB, false),
            _ => layout_key(c).ok_or_else(|| anyhow::anyhow!("'{c}' has no key on this keyboard layout; type it with the normal method"))?,
        };
        // SAFETY: MapVirtualKeyW only reads the keyboard layout.
        let scan = unsafe { MapVirtualKeyW(vk as u32, windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC) } as u16;
        if scan == 0 {
            bail!("'{c}' has no scan code on this keyboard layout");
        }
        keys.push((scan, shift));
    }
    let expected = hwnd.map(|h| HWND(h as *mut c_void));
    let _timer = FineTimer::new();
    use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_SCANCODE as SC;
    const SHIFT_SCAN: u16 = 0x2A;
    for (scan, shift) in keys {
        check(cancel)?;
        ensure_foreground(expected)?;
        if shift {
            send(&[key_input(0, SHIFT_SCAN, SC)])?;
            std::thread::sleep(Duration::from_millis(8));
        }
        let typed = send(&[key_input(0, scan, SC)]).and_then(|_| {
            std::thread::sleep(Duration::from_millis(35));
            send(&[key_input(0, scan, SC | KEYEVENTF_KEYUP)])
        });
        if shift {
            std::thread::sleep(Duration::from_millis(8));
            send(&[key_input(0, SHIFT_SCAN, SC | KEYEVENTF_KEYUP)])?;
        }
        typed?;
        pause(30, cancel)?;
    }
    Ok(())
}

/// Presses and releases `vk` with a short hold, with shift around it if asked, after checking that the
/// expected window is still in front. Shift is always released.
fn press(vk: u16, shift: bool, cancel: &AtomicBool, expected: Option<HWND>) -> Result<()> {
    check(cancel)?;
    ensure_foreground(expected)?;
    if shift {
        send(&[vk_event(VK_SHIFT, false, false)])?;
        std::thread::sleep(Duration::from_millis(HOLD_MS));
    }
    let typed = check(cancel).and_then(|_| ensure_foreground(expected)).and_then(|_| send(&[vk_event(vk, false, false)])).and_then(|_| {
        std::thread::sleep(Duration::from_millis(HOLD_MS));
        send(&[vk_event(vk, false, true)])
    });
    if shift {
        std::thread::sleep(Duration::from_millis(HOLD_MS));
        send(&[vk_event(VK_SHIFT, false, true)])?;
    }
    typed
}


/// The key (and whether shift is needed) that types `c` on the current layout, if a plain or shifted key
/// does. AltGr/ctrl combinations, dead keys and control characters return None.
pub(crate) fn layout_key(c: char) -> Option<(u16, bool)> {
    if c.is_control() {
        return None;
    }
    let mut units = [0u16; 2];
    if c.encode_utf16(&mut units).len() != 1 {
        return None;
    }
    // SAFETY: both calls only read the current keyboard layout.
    unsafe {
        let r = VkKeyScanW(units[0]);
        if r == -1 {
            return None;
        }
        let (vk, mods) = ((r as u16) & 0xFF, ((r as u16) >> 8) & 0xFF);
        if mods & !1 != 0 {
            return None;
        }
        if MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) & 0x8000_0000 != 0 {
            return None; // dead key: it would wait for the next key and combine
        }
        Some((vk, mods & 1 != 0))
    }
}

fn caps_lock_on() -> bool {
    // SAFETY: GetKeyState only reads this thread's view of the keyboard.
    unsafe { GetKeyState(VK_CAPITAL as i32) & 1 != 0 }
}

/// Down/up `KEYEVENTF_UNICODE` events for each UTF-16 unit of `c` (two units for surrogate pairs).
pub(crate) fn unicode_events(c: char) -> Vec<windows::Win32::UI::Input::KeyboardAndMouse::INPUT> {
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    // All downs, then all ups: a surrogate pair must arrive as two consecutive key-downs to be joined.
    let downs = units.iter().map(|&u| key_input(0, u, KEYEVENTF_UNICODE));
    let ups = units.iter().map(|&u| key_input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    downs.chain(ups).collect()
}

/// Lets the foreground app catch up: returns once its thread has processed the input queue (or 250 ms passed).
fn wait_for_foreground() {
    // SAFETY: WM_NULL does nothing; the timeout and SMTO_ABORTIFHUNG bound the wait.
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            for _ in 0..2 {
                SendMessageTimeoutW(fg, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 250, None);
            }
        }
    }
}

/// Pastes through the clipboard, then restores `saved` (the user's clipboard). Ctrl+V is only pressed while the
/// expected window is in front.
fn paste(text: &str, saved: SavedClipboard, cancel: &AtomicBool, expected: Option<HWND>) -> Result<()> {
    write_clipboard_text(&to_crlf(text), true).context("could not put the text on the clipboard")?;
    // SAFETY: no preconditions.
    let ours = unsafe { GetClipboardSequenceNumber() };
    let pasted = press_keys_guarded("ctrl+v", cancel, expected);
    // Even when cancelled, the app may still be reading the clipboard: let it take our text first, so the
    // user's old clipboard is never pasted by mistake.
    wait_for_foreground();
    std::thread::sleep(Duration::from_millis(RESTORE_AFTER_MS));
    // Restore unless someone (the user) copied something new meanwhile. A failed restore is not worth failing
    // the paste for.
    // SAFETY: no preconditions.
    if unsafe { GetClipboardSequenceNumber() } == ours {
        let _ = match saved {
            SavedClipboard::Text(old) => write_clipboard_text(&old, false),
            SavedClipboard::Empty => clear_clipboard(),
        };
    }
    pasted
}

/// Edit controls want Windows line endings.
pub(crate) fn to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut prev = '\0';
    for c in text.chars() {
        if c == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(c);
        prev = c;
    }
    out
}

/// Holds the clipboard open; closes it on drop.
pub(crate) struct ClipboardLock;

impl ClipboardLock {
    /// Opens the clipboard, retrying briefly while another app holds it.
    pub(crate) fn open() -> Result<ClipboardLock> {
        for _ in 0..20 {
            // SAFETY: OpenClipboard with no owner window is allowed; closed in Drop.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(ClipboardLock);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        bail!("the clipboard is busy (another app has it open)")
    }
}

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        // SAFETY: we opened the clipboard in open().
        let _ = unsafe { CloseClipboard() };
    }
}

/// The user's clipboard, saved so a paste can put it back exactly.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SavedClipboard {
    Empty,
    Text(String),
}

/// Whether a clipboard with these formats can be borrowed for a paste: only if it is empty or holds nothing but
/// plain text. Images, files and rich text would not survive the restore.
fn formats_are_plain(formats: &[u32]) -> bool {
    formats.iter().all(|f| TEXT_FORMATS.contains(f))
}

/// Saves the clipboard when it is empty or holds only plain text. `None` when it holds anything else, can't be
/// opened, or its text can't be read: then Foxy types instead of pasting, so nothing of the user's is lost.
pub(crate) fn save_plain_clipboard() -> Option<SavedClipboard> {
    // One open for the check and the read, so the clipboard can't change in between.
    let _lock = ClipboardLock::open().ok()?;
    let mut formats = Vec::new();
    let mut format = 0u32;
    loop {
        // SAFETY: the clipboard is open; EnumClipboardFormats only reads the format list.
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            break;
        }
        formats.push(format);
    }
    if !formats_are_plain(&formats) {
        return None;
    }
    if formats.is_empty() {
        return Some(SavedClipboard::Empty);
    }
    read_text_locked().map(SavedClipboard::Text)
}

/// The clipboard's Unicode text. The caller holds a [`ClipboardLock`].
pub(crate) fn read_text_locked() -> Option<String> {
    // SAFETY: the clipboard is open; the handle is owned by the clipboard and only read while locked.
    unsafe {
        IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).ok()?;
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let global = HGLOBAL(handle.0);
        let ptr = GlobalLock(global) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let max = GlobalSize(global) / 2;
        let len = (0..max).take_while(|&i| *ptr.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(global);
        Some(text)
    }
}

/// Replaces the clipboard with `text`. With `private`, also marks it so clipboard history and cloud clipboard
/// skip it (what Foxy types may be sensitive).
pub(crate) fn write_clipboard_text(text: &str, private: bool) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _lock = ClipboardLock::open()?;
    // SAFETY: the clipboard is open; the global block is sized for `wide` and, once SetClipboardData succeeds,
    // owned by the system (we free it only on failure).
    unsafe {
        EmptyClipboard()?;
        let global = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
        let ptr = GlobalLock(global) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(global));
            bail!("could not lock clipboard memory");
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(global);
        if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))) {
            let _ = GlobalFree(Some(global));
            return Err(e.into());
        }
        if private {
            for name in [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
                let format = RegisterClipboardFormatW(name);
                if format == 0 {
                    continue;
                }
                // A DWORD 0 means "no" for the two Can* formats; the Exclude format just has to be present.
                if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, 4) {
                    let p = GlobalLock(g) as *mut u32;
                    if !p.is_null() {
                        *p = 0;
                        let _ = GlobalUnlock(g);
                    }
                    if SetClipboardData(format, Some(HANDLE(g.0))).is_err() {
                        let _ = GlobalFree(Some(g));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn clear_clipboard() -> Result<()> {
    let _lock = ClipboardLock::open()?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard()? };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_keys_for_plain_characters() {
        // Letters and space are on every layout; control characters never go through the layout.
        assert!(layout_key('a').is_some_and(|(_, shift)| !shift));
        assert!(layout_key('A').is_some_and(|(_, shift)| shift));
        assert_eq!(layout_key(' '), Some((0x20, false)));
        assert_eq!(layout_key('\u{7}'), None);
        assert_eq!(layout_key('✓'), None);
        assert_eq!(layout_key('🦊'), None);
    }

    #[test]
    fn refuses_to_type_when_the_target_is_not_in_front() {
        // A handle that is never the foreground window: nothing may be sent.
        let flag = AtomicBool::new(false);
        let err = type_text_into(0x1, "x", &flag).unwrap_err().to_string();
        assert!(err.contains("window in front changed"), "{err}");
        let long = "y".repeat(401);
        assert!(type_text_into(0x1, &long, &flag).is_err());
        assert!(crate::keys::press_keys_into(0x1, "enter", &flag).is_err());
    }

    #[test]
    fn only_a_plain_text_clipboard_may_be_borrowed() {
        // Empty, or nothing but CF_TEXT / CF_OEMTEXT / CF_UNICODETEXT / CF_LOCALE: safe to save and restore.
        assert!(formats_are_plain(&[]));
        assert!(formats_are_plain(&[13, 16, 1, 7]));
        // An image (CF_DIB 8, CF_BITMAP 2), files (CF_HDROP 15) or a registered rich-text format: type instead,
        // whatever the length of the text.
        assert!(!formats_are_plain(&[13, 8]));
        assert!(!formats_are_plain(&[15]));
        assert!(!formats_are_plain(&[2]));
        assert!(!formats_are_plain(&[13, 1, 0xC0F1]));
    }

    #[test]
    fn crlf_conversion() {
        assert_eq!(to_crlf("a\nb"), "a\r\nb");
        assert_eq!(to_crlf("a\r\nb"), "a\r\nb");
        assert_eq!(to_crlf("\n\n"), "\r\n\r\n");
    }

    #[test]
    fn unicode_events_cover_surrogate_pairs() {
        assert_eq!(unicode_events('é').len(), 2);
        assert_eq!(unicode_events('🦊').len(), 4);
        // SAFETY: reading the `ki` member of events we built as keyboard input.
        let scans: Vec<u16> = unicode_events('🦊').iter().map(|e| unsafe { e.Anonymous.ki.wScan }).collect();
        assert_eq!(scans, vec![0xD83E, 0xDD8A, 0xD83E, 0xDD8A]);
    }
}
