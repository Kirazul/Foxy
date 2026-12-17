//! Opening apps, files and URLs.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, anyhow};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use crate::input::foreground_root;
use crate::keys::{press_keys, press_keys_into};
use crate::typing::type_text_into;

/// Opens a URL, file, folder or app and says what happened.
///
/// URLs and existing paths open with their default handler. Other names go to the shell, which knows programs
/// on the PATH and registered App Paths (`notepad`, `chrome`, `msedge`, `winword`…), optionally followed by
/// arguments (`notepad C:\notes.txt`). If the shell doesn't know the name, Foxy searches for it in the Start menu.
pub fn launch(target: &str) -> Result<String> {
    let target = target.trim();
    if target.is_empty() {
        return Err(anyhow!("nothing to launch"));
    }
    let expanded = expand_env(target);
    if is_url(&expanded) || std::path::Path::new(&expanded).exists() {
        shell_open(&expanded, None).map_err(|e| anyhow!("could not open {expanded}: {e}"))?;
        return Ok(format!("opened {expanded}"));
    }
    if shell_open(&expanded, None).is_ok() {
        return Ok(format!("started {expanded}"));
    }
    if let Some((program, args)) = split_program(&expanded)
        && shell_open(program, Some(args)).is_ok()
    {
        return Ok(format!("started {program} {args}"));
    }
    start_menu(target)?;
    Ok(format!("searched the Start menu for \"{target}\" and pressed Enter"))
}

/// Start-menu fallback: Win, type the name, Enter. Typing only happens if Start actually came to the front,
/// and stops if anything else takes the foreground.
fn start_menu(name: &str) -> Result<()> {
    let never = AtomicBool::new(false);
    let before = foreground_root();
    press_keys("win", &never)?;
    std::thread::sleep(Duration::from_millis(450));
    let start = foreground_root();
    if start == before || start.is_invalid() {
        return Err(anyhow!("could not open the Start menu to search for \"{name}\""));
    }
    let start = start.0 as isize;
    type_text_into(start, name, &never)?;
    std::thread::sleep(Duration::from_millis(700));
    press_keys_into(start, "enter", &never)
}

/// `ShellExecuteExW("open")` without error dialogs, on a short-lived STA thread as the shell requires, so the
/// caller's COM apartment is left alone.
fn shell_open(file: &str, params: Option<&str>) -> Result<()> {
    let file = HSTRING::from(file);
    let params = params.map(HSTRING::from);
    std::thread::spawn(move || -> Result<()> {
        // SAFETY: COM is initialised for this thread only and uninitialised before it ends (when it succeeded);
        // the info struct points at HSTRINGs that live until the call returns.
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
                lpVerb: w!("open"),
                lpFile: PCWSTR(file.as_ptr()),
                lpParameters: params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let result = ShellExecuteExW(&mut info);
            if com.is_ok() {
                CoUninitialize();
            }
            result.map_err(Into::into)
        }
    })
    .join()
    .map_err(|_| anyhow!("the launcher thread crashed"))?
}

/// Expands `%VARS%`; returns the input unchanged on failure.
fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let src = HSTRING::from(s);
    let mut buf = vec![0u16; 4096];
    // SAFETY: the buffer is a valid writable slice; the result is the needed length including the NUL.
    let n = unsafe { ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..n - 1])
}

/// "https://…", "mailto:…", "ms-settings:display" — a scheme of 2+ characters (so "C:\" is a path).
pub(crate) fn is_url(s: &str) -> bool {
    match s.split_once(':') {
        Some((scheme, _)) => {
            scheme.len() >= 2
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        None => false,
    }
}

/// "notepad C:\a.txt" -> ("notepad", "C:\a.txt"); a quoted program keeps its spaces.
pub(crate) fn split_program(s: &str) -> Option<(&str, &str)> {
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        let args = rest[end + 1..].trim();
        return (!args.is_empty()).then(|| (&rest[..end], args));
    }
    let (program, args) = s.split_once(char::is_whitespace)?;
    let args = args.trim();
    (!args.is_empty()).then_some((program, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_urls_but_not_drive_paths() {
        assert!(is_url("https://example.com"));
        assert!(is_url("mailto:a@b.c"));
        assert!(is_url("ms-settings:display"));
        assert!(!is_url(r"C:\Windows\notepad.exe"));
        assert!(!is_url("notepad"));
        assert!(!is_url("1x:foo"));
    }

    #[test]
    fn splits_program_and_arguments() {
        assert_eq!(split_program(r"notepad C:\a.txt"), Some(("notepad", r"C:\a.txt")));
        assert_eq!(split_program(r#""C:\Program Files\x.exe" --flag"#), Some((r"C:\Program Files\x.exe", "--flag")));
        assert_eq!(split_program("notepad"), None);
        assert_eq!(split_program("notepad   "), None);
    }

    #[test]
    fn expands_environment_variables() {
        let windir = std::env::var("windir").unwrap_or_default();
        assert_eq!(expand_env(r"%windir%\notepad.exe"), format!(r"{windir}\notepad.exe"));
        assert_eq!(expand_env("plain"), "plain");
    }
}
