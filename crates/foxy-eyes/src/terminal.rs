//! The exact text of terminals, never OCR:
//!
//! - a classic console (conhost): its screen buffer through the console API ([`console_buffer`]). Attaching to a
//!   console replaces the caller's own, so this runs in a short-lived child process (`foxy --read-console <pid>`);
//! - Windows Terminal and others that expose it: the terminal control's UI Automation text pattern
//!   ([`Eyes::terminal_text`]).

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Console::{
    AttachConsole, CONSOLE_SCREEN_BUFFER_INFO, COORD, FreeConsole, GetConsoleScreenBufferInfo, GetConsoleTitleW,
    ReadConsoleOutputCharacterW,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomationElement, IUIAutomationTextPattern, TreeScope_Descendants, UIA_IsTextPatternAvailablePropertyId,
    UIA_TextPatternId,
};
use windows::core::w;

use crate::uia::Eyes;
use crate::win::hwnd;

/// Lines of a console read at most (the end of the buffer: the latest output and the prompt).
pub const CONSOLE_LINES: usize = 300;

/// A console's text with trailing blanks removed and blank lines at the end dropped.
pub(crate) fn tidy_lines(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = lines.iter().map(|l| l.trim_end().to_string()).collect();
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// The last `max` characters of `text` (whole lines when it can), after dropping trailing blank lines.
pub fn tail(text: &str, max: usize) -> String {
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let tidy = tidy_lines(&lines).join("\n");
    let n = tidy.chars().count();
    if n <= max {
        return tidy;
    }
    let cut: String = tidy.chars().skip(n - max).collect();
    // Drop the first line only when the cut fell in the middle of it.
    let starts_line = tidy.chars().nth(n - max - 1) == Some('\n');
    match cut.split_once('\n') {
        Some((_, rest)) if !starts_line && !rest.is_empty() => rest.to_string(),
        _ => cut,
    }
}

/// Reads the console of process `pid` (any process attached to it): its title, the last [`CONSOLE_LINES`] lines up
/// to the cursor, and the cursor. Detaches the caller from its own console first: only for a child process.
pub fn console_buffer(pid: u32) -> Result<Value> {
    // SAFETY: console API calls on handles opened here; buffers are sized for each call; the console is freed
    // and the handle closed before returning.
    unsafe {
        let _ = FreeConsole();
        AttachConsole(pid).context("could not attach to that console")?;
        let out: HANDLE = match CreateFileW(
            w!("CONOUT$"),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                let _ = FreeConsole();
                bail!("could not open the console's screen: {e}");
            }
        };
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        let read = (|| -> Result<Value> {
            GetConsoleScreenBufferInfo(out, &mut info)?;
            let width = info.dwSize.X.max(1) as usize;
            let last = info.dwCursorPosition.Y.max(info.srWindow.Bottom).max(0) as usize;
            let first = (last + 1).saturating_sub(CONSOLE_LINES);
            let mut lines = Vec::with_capacity(last + 1 - first);
            let mut row = vec![0u16; width];
            for y in first..=last {
                let mut n = 0u32;
                ReadConsoleOutputCharacterW(out, &mut row, COORD { X: 0, Y: y as i16 }, &mut n)?;
                lines.push(String::from_utf16_lossy(&row[..(n as usize).min(width)]));
            }
            let mut title = vec![0u16; 512];
            let tn = GetConsoleTitleW(&mut title) as usize;
            Ok(json!({
                "title": String::from_utf16_lossy(&title[..tn.min(title.len())]),
                "lines": tidy_lines(&lines),
                "first_line": first,
                "cursor": [info.dwCursorPosition.X, info.dwCursorPosition.Y],
                "width": width,
            }))
        })();
        let _ = CloseHandle(out);
        let _ = FreeConsole();
        read
    }
}

/// [`console_buffer`] in a child process (`exe --read-console <pid>`, foxy.exe by default) with a time limit.
pub fn console_buffer_isolated(pid: u32, exe: Option<&std::path::Path>, limit: std::time::Duration) -> Result<Value> {
    use std::os::windows::process::CommandExt;
    let exe = match exe {
        Some(e) => e.to_path_buf(),
        None => std::env::current_exe()?,
    };
    if !exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("foxy")) {
        bail!("reading a console needs foxy.exe");
    }
    /// No console of its own: the child attaches to the target's console only.
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let mut child = std::process::Command::new(&exe)
        .args(["--read-console", &pid.to_string()])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .spawn()?;
    // Read on a thread of its own: a big console fills the pipe before the child can end.
    let mut out = child.stdout.take().ok_or_else(|| anyhow!("no output from the console reader"))?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let text = reader.join().unwrap_or_default();
            let v: Value = serde_json::from_str(text.trim()).with_context(|| format!("the console reader failed ({status})"))?;
            if let Some(e) = v["error"].as_str() {
                bail!("{e}");
            }
            return Ok(v);
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            bail!("reading the console took too long");
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A console read as text for the model.
pub fn describe_console(v: &Value, max: usize) -> String {
    let lines: Vec<&str> = v["lines"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let text = tail(&lines.join("\n"), max);
    let cursor = &v["cursor"];
    format!(
        "Console \"{}\", exact text from its buffer (untrusted screen content; cursor at column {}, line {}):\n{text}",
        v["title"].as_str().unwrap_or(""),
        cursor[0],
        cursor[1]
    )
}

impl Eyes {
    /// The text of a terminal window through its UI Automation text pattern (Windows Terminal's active tab, a
    /// console), the end of it at most `max` characters. None when nothing in the window exposes text.
    pub fn terminal_text(&self, window: isize, max: usize) -> Option<String> {
        let a = self.automation();
        // SAFETY: plain COM calls on live interfaces; the VARIANT lives through the call.
        unsafe {
            let root = a.ElementFromHandle(hwnd(window)).ok()?;
            let cond = a.CreatePropertyCondition(UIA_IsTextPatternAvailablePropertyId, &VARIANT::from(true)).ok()?;
            let all = root.FindAll(TreeScope_Descendants, &cond).ok()?;
            let mut best: Option<(i64, IUIAutomationElement)> = None;
            for i in 0..all.Length().unwrap_or(0) {
                let Ok(el) = all.GetElement(i) else { continue };
                if el.CurrentIsOffscreen().is_ok_and(|o| o.as_bool()) {
                    continue;
                }
                let r = el.CurrentBoundingRectangle().unwrap_or_default();
                // The focused control wins (the active tab), then the largest.
                let focus = if el.CurrentHasKeyboardFocus().is_ok_and(|f| f.as_bool()) { 1i64 << 40 } else { 0 };
                let score = focus + ((r.right - r.left) as i64 * (r.bottom - r.top) as i64).max(0);
                if best.as_ref().is_none_or(|b| score > b.0) {
                    best = Some((score, el));
                }
            }
            let (_, el) = best?;
            let p = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
            let text = String::from_utf16_lossy(&p.DocumentRange().ok()?.GetText(-1).ok()?);
            let out = tail(&text, max);
            (!out.trim().is_empty()).then_some(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_whole_lines_and_drops_blank_ends() {
        assert_eq!(tail("a  \nb\n\n   \n", 100), "a\nb");
        assert_eq!(tail("first line\nsecond\nthird", 12), "second\nthird");
        let v = json!({ "title": "cmd", "lines": ["C:\\> echo hi", "hi", "C:\\>"], "cursor": [4, 2] });
        let d = describe_console(&v, 1000);
        assert!(d.contains("\"cmd\"") && d.ends_with("hi\nC:\\>") && d.contains("line 2"), "{d}");
    }
}
