//! Launching foxy.exe again while Foxy runs: the new process only wakes the running one up and exits at once,
//! showing nothing itself. The running Foxy peeks out and says how to reach him (see `app::say_here`).
//!
//! The signal is a named auto-reset event in the user's session. The new process also lets any process take
//! the foreground once (`AllowSetForegroundWindow`), the right it got from the user's double-click, so the
//! running Foxy may bring the chat forward when the user then clicks him.

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::HSTRING;

/// A separate test copy of Foxy (`FOXY_INSTANCE=<name>` in the process environment): its own "one Foxy" lock
/// and relaunch signal, so it never meets the user's own running Foxy, and it never moves saved settings.
pub fn instance() -> Option<String> {
    std::env::var("FOXY_INSTANCE").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The name of a per-session object, e.g. `Local\FoxyAgent-1` (or `Local\FoxyAgent-1-<instance>`).
pub fn object_name(base: &str) -> HSTRING {
    HSTRING::from(match instance() {
        Some(i) => format!("Local\\{base}-{i}"),
        None => format!("Local\\{base}"),
    })
}

fn name() -> HSTRING {
    object_name("FoxyAgent-1-relaunch")
}

/// The running Foxy's end: signalled once per launch of another copy.
pub struct Relaunched(HANDLE);

// SAFETY: an event handle may be waited on from any thread.
unsafe impl Send for Relaunched {}

impl Relaunched {
    /// Block until another copy is launched. False if the wait fails (the handle is gone).
    pub fn wait(&self) -> bool {
        // SAFETY: our own valid event handle.
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
    }
}

impl Drop for Relaunched {
    fn drop(&mut self) {
        // SAFETY: our own handle, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The running Foxy: create the event that later launches signal.
pub fn listen() -> Option<Relaunched> {
    // SAFETY: named auto-reset event, initially off; default security (this user's session).
    unsafe { CreateEventW(None, false, false, &name()) }.ok().map(Relaunched)
}

/// A second launch: wake the running Foxy. False if it doesn't listen (an older version).
pub fn signal() -> bool {
    // SAFETY: opens an existing named event with the right to set it; the handle is closed right after.
    unsafe {
        let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, &name()) else { return false };
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let ok = SetEvent(ev).is_ok();
        let _ = CloseHandle(ev);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_wakes_the_listener() {
        // A throwaway name, so the user's running Foxy is never signalled by the test.
        let name = windows::core::HSTRING::from(format!("Local\\FoxyAgent-test-{}", std::process::id()));
        // SAFETY: as in `listen` and `signal`, with the test's own name.
        unsafe {
            let ours = CreateEventW(None, false, false, &name).unwrap();
            assert_ne!(WaitForSingleObject(ours, 0), WAIT_OBJECT_0, "not signalled yet");
            let theirs = OpenEventW(EVENT_MODIFY_STATE, false, &name).unwrap();
            SetEvent(theirs).unwrap();
            assert_eq!(WaitForSingleObject(ours, 1000), WAIT_OBJECT_0);
            assert_ne!(WaitForSingleObject(ours, 0), WAIT_OBJECT_0, "auto-reset: one wake per launch");
            let _ = CloseHandle(theirs);
            let _ = CloseHandle(ours);
        }
    }
}
