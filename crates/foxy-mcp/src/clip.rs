//! The clipboard, for pasting text: faster than typing long text, and immune to keyboard layouts, IMEs and
//! editors that auto-close brackets. The user's clipboard text is put back afterwards, and Foxy's text is marked
//! so Windows keeps it out of clipboard history (Win+V) and cloud sync.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::w;

/// Another app may hold the clipboard for a moment: retry opening it this long.
const OPEN_TIMEOUT: Duration = Duration::from_millis(500);

/// The clipboard, open until dropped.
struct Open;

impl Open {
    fn new() -> Result<Open> {
        let start = Instant::now();
        loop {
            // SAFETY: no owner window; closed in Drop.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(Open);
            }
            if start.elapsed() > OPEN_TIMEOUT {
                bail!("the clipboard is busy (another app holds it)");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by `Open::new` on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

/// The clipboard's text, if it holds text.
pub fn read_text() -> Result<Option<String>> {
    let _open = Open::new()?;
    // SAFETY: the clipboard is open; the handle is owned by the clipboard and only read while locked.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return Ok(None);
        }
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32)?;
        let global = HGLOBAL(handle.0);
        let ptr = GlobalLock(global) as *const u16;
        if ptr.is_null() {
            return Ok(None);
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(global);
        Ok(Some(text))
    }
}

/// Puts `text` on the clipboard. `private` marks it to stay out of clipboard history and cloud sync.
pub fn write_text(text: &str, private: bool) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _open = Open::new()?;
    // SAFETY: the clipboard is open. The global block is sized for `wide` and filled while locked; after a
    // successful SetClipboardData the system owns it, otherwise it is freed here.
    unsafe {
        EmptyClipboard()?;
        let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
        let ptr = GlobalLock(mem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(anyhow!("could not lock clipboard memory"));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))) {
            let _ = GlobalFree(Some(mem));
            return Err(e.into());
        }
        if private {
            // Documented by Windows: any data in this format keeps the clipboard out of history and sync.
            let format = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            if format != 0
                && let Ok(flag) = GlobalAlloc(GMEM_MOVEABLE, 4)
                && SetClipboardData(format, Some(HANDLE(flag.0))).is_err()
            {
                let _ = GlobalFree(Some(flag));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Touches the real clipboard (only its text is put back), so it runs only on request:
    /// `cargo test -p foxy-mcp -- --ignored`.
    #[test]
    #[ignore]
    fn round_trips_text_and_restores() {
        let before = read_text().unwrap_or(None);
        write_text("Foxy é ✓ test\nline 2", true).unwrap();
        assert_eq!(read_text().unwrap().as_deref(), Some("Foxy é ✓ test\nline 2"));
        if let Some(text) = before {
            write_text(&text, false).unwrap();
        }
    }
}
