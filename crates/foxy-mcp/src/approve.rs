//! Asking the person at the PC: a plain, always-on-top system dialog.

use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
};
use windows::core::HSTRING;

/// Show "Foxy — allow this?" with the action and the guard's reason. Blocks; true only for Yes.
pub fn ask(action: &str, reason: &str) -> bool {
    let body = format!(
        "An AI assistant connected through Foxy wants to:\n\n    {action}\n\nWhy Foxy asks: {reason}\n\nAllow it?"
    );
    // No is the default button, so an Enter typed by someone who didn't see the dialog pop up refuses.
    // SAFETY: both strings are valid, NUL-terminated HSTRINGs for the duration of the call; no owner window.
    let answer = unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(body),
            &HSTRING::from("Foxy \u{2014} allow this?"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    answer == IDYES
}
