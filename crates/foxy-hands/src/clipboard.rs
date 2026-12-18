//! The clipboard as a tool: read and write text, and paste a picture into the window Foxy works in.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, bail};
use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::System::DataExchange::{EmptyClipboard, GetClipboardSequenceNumber, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::core::w;

use crate::picture::Picture;
use crate::typing::{ClipboardLock, SavedClipboard, clear_clipboard, read_text_locked, save_plain_clipboard, write_clipboard_text};

/// How long a pasted picture stays on the clipboard before the user's text comes back (apps read it late).
const RESTORE_AFTER_MS: u64 = 700;
/// `CF_DIB`.
const CF_DIB: u32 = 8;

/// The clipboard's text, if it holds any.
pub fn read_text() -> Result<Option<String>> {
    let _lock = ClipboardLock::open()?;
    Ok(read_text_locked())
}

/// Replaces the clipboard with `text` (it stays there, like the user's own copy).
pub fn write_text(text: &str) -> Result<()> {
    write_clipboard_text(&crate::typing::to_crlf(text), false)
}

/// Puts `bytes` on the open clipboard as `format`.
///
/// # Safety
/// The clipboard must be open and emptied by this thread.
unsafe fn put(format: u32, bytes: &[u8]) -> Result<()> {
    // SAFETY: the block is sized for `bytes`; once SetClipboardData succeeds the system owns it.
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let ptr = GlobalLock(global) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(global));
            bail!("could not lock clipboard memory");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(global);
        if let Err(e) = SetClipboardData(format, Some(HANDLE(global.0))) {
            let _ = GlobalFree(Some(global));
            return Err(e.into());
        }
    }
    Ok(())
}

/// Puts a picture on the clipboard: `CF_DIB` on white (Paint, Office, most apps) and `PNG` with transparency
/// (browsers, Word, chat apps).
pub fn write_picture(pic: &Picture) -> Result<()> {
    let _lock = ClipboardLock::open()?;
    // SAFETY: the clipboard is open (the lock) and emptied first.
    unsafe {
        EmptyClipboard()?;
        put(CF_DIB, &pic.dib((255, 255, 255)))?;
        let png = RegisterClipboardFormatW(w!("PNG"));
        if png != 0 {
            let _ = put(png, &pic.png);
        }
    }
    Ok(())
}

/// What happened to the user's clipboard during a paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restored {
    /// Their text (or empty clipboard) is back.
    Yes,
    /// It held something Foxy can't save (an image, files, rich text): the picture stays on it.
    Replaced,
    /// They copied something new meanwhile: left alone.
    TheirsNewer,
}

/// Pastes a picture with ctrl+v into the window in front (which must be `hwnd` when given), then restores the
/// user's clipboard when it held only text. Run inside a borrow of the real keyboard.
pub fn paste_picture(hwnd: Option<isize>, pic: &Picture, cancel: &AtomicBool) -> Result<Restored> {
    let saved = save_plain_clipboard();
    write_picture(pic)?;
    // SAFETY: no preconditions.
    let ours = unsafe { GetClipboardSequenceNumber() };
    let pasted = match hwnd {
        Some(h) => crate::press_keys_into(h, "ctrl+v", cancel),
        None => crate::press_keys("ctrl+v", cancel),
    };
    std::thread::sleep(Duration::from_millis(RESTORE_AFTER_MS));
    // SAFETY: no preconditions.
    let restored = if unsafe { GetClipboardSequenceNumber() } != ours {
        Restored::TheirsNewer
    } else {
        match saved {
            Some(SavedClipboard::Text(old)) => {
                let _ = write_clipboard_text(&old, false);
                Restored::Yes
            }
            Some(SavedClipboard::Empty) => {
                let _ = clear_clipboard();
                Restored::Yes
            }
            None => Restored::Replaced,
        }
    };
    pasted.map(|_| restored)
}
