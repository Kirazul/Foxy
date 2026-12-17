//! Borrowing the real mouse and keyboard for the few actions that need them while the user shares the PC:
//! clicks on canvases and web elements without UI Automation patterns, right and double clicks, shortcuts with
//! modifiers, typing into apps that take no messages.
//!
//! A borrow waits until the user's hands are still (no input for 300 ms, at most 3 s), remembers their pointer
//! position and the window they had in front, brings Foxy's window forward if the action needs it, acts fast (no
//! visible glide: Foxy's own pointer shows the motion), then puts the pointer and the user's window back. Any
//! user input during the borrow stops it at once (held buttons and keys are released) with [`Interrupted`]; the
//! caller retries later instead of ending the task.
//!
//! Keyboard focus is shared on Windows: keys go to the window in front, so every borrowed key press needs Foxy's
//! window in front for its duration (system-wide keys like win+r excepted).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use foxy_core::presence;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::Cancelled;
use crate::focus::{focus_window, foreground_top, is_window, window_process_id};
use crate::input::{check, cursor_pos, virtual_screen};
use crate::mouse::move_abs;

/// How long the user's hands must be still before Foxy borrows the real input.
pub const QUIET: Duration = Duration::from_millis(300);
/// Longest wait for that; after it Foxy tries anyway (and stops again if the user is still busy).
pub const MAX_WAIT: Duration = Duration::from_secs(3);

/// The error a borrowed action returns when the user used the mouse or keyboard during it. Foxy gave the input
/// back at once; try again once the user is still.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupted;

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted: the user used the mouse or keyboard, so Foxy gave them back")
    }
}

impl std::error::Error for Interrupted {}

/// What a borrow did besides the action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Borrowed {
    /// A window that came to the front because of the action (a dialog, a menu, a launched app), if any.
    pub opened: Option<isize>,
    /// Time spent waiting for the user's hands to be still.
    pub waited: Duration,
    /// Time Foxy held the real input.
    pub held: Duration,
}

/// The decision of one wait step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Quiet {
    Go,
    Wait,
}

/// Go when the user has been still long enough and holds no button or modifier, or when Foxy has waited
/// [`MAX_WAIT`] already.
pub(crate) fn quiet_step(idle: Duration, holding: bool, waited: Duration) -> Quiet {
    if waited >= MAX_WAIT || (idle >= QUIET && !holding) { Quiet::Go } else { Quiet::Wait }
}

/// True while the user holds a mouse button or a modifier key.
fn holding() -> bool {
    // Buttons, Shift, Ctrl, Alt, both Windows keys.
    const KEYS: [i32; 8] = [0x01, 0x02, 0x04, 0x10, 0x11, 0x12, 0x5B, 0x5C];
    // SAFETY: plain key-state queries.
    KEYS.iter().any(|&k| unsafe { GetAsyncKeyState(k) } < 0)
}

/// Waits until the user's hands are still (see [`quiet_step`]). Returns how long it waited.
pub fn wait_for_quiet(cancel: &AtomicBool) -> Result<Duration> {
    let start = Instant::now();
    loop {
        check(cancel)?;
        if quiet_step(presence::idle(), holding(), start.elapsed()) == Quiet::Go {
            return Ok(start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether to bring the user's window back to the front after a borrow: when they had a real window in front
/// (not Foxy's own, not the one Foxy works in) and the window in front now is one Foxy put there (or none: the
/// switch Foxy started is still under way), not one the user picked meanwhile.
pub(crate) fn give_back(user: isize, user_is_foxy: bool, work: Option<isize>, now: isize, opened: Option<isize>) -> bool {
    user != 0 && !user_is_foxy && Some(user) != work && now != user && (now == 0 || Some(now) == work || Some(now) == opened)
}

/// The window in front once a switch has finished: Windows reports none for a moment while it activates one.
fn settled_foreground() -> isize {
    let start = Instant::now();
    loop {
        let now = foreground_top();
        if now != 0 || start.elapsed() >= Duration::from_millis(150) {
            return now;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Runs `act` with the real mouse and keyboard (see the module docs). With `work`, that window is brought to the
/// front first. `act` gets the flag to pass to the input functions as their cancel flag: it is set by the user's
/// next input and by Stop. Errors: [`Cancelled`] when the task was stopped, [`Interrupted`] when the user used the
/// input during the borrow, else what `act` returned.
pub fn borrow<T>(work: Option<isize>, cancel: &AtomicBool, act: impl FnOnce(&AtomicBool) -> Result<T>) -> Result<(T, Borrowed)> {
    let waited = wait_for_quiet(cancel)?;
    let pointer = cursor_pos();
    let user = foreground_top();
    let me = std::process::id();
    presence::begin_borrow();
    let started = Instant::now();
    let flag = presence::interrupt_flag();
    let outcome = (|| {
        if let Some(w) = work {
            focus_window(w)?;
        }
        check(flag)?;
        act(flag)
    })();
    let now = settled_foreground();
    let held = started.elapsed();
    // Everything is put back while the borrow still holds the user's input back: a key they press meanwhile
    // must not land in Foxy's window before theirs is in front again.
    if let Some((x, y)) = pointer
        && cursor_pos() != Some((x, y))
    {
        let _ = move_abs(x, y, virtual_screen());
    }
    let opened = (now != 0 && now != user && Some(now) != work && window_process_id(now) != me).then_some(now);
    if give_back(user, window_process_id(user) == me, work, now, opened) && is_window(user) {
        let _ = focus_window(user);
    }
    let interrupted = presence::end_borrow();
    let info = Borrowed { opened, waited, held };
    match outcome {
        Ok(v) => Ok((v, info)),
        Err(_) if cancel.load(Ordering::SeqCst) => Err(Cancelled.into()),
        Err(e) if interrupted || e.downcast_ref::<Cancelled>().is_some() => Err(Interrupted.into()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_still_hands_but_not_forever() {
        let ms = Duration::from_millis;
        assert_eq!(quiet_step(ms(300), false, ms(0)), Quiet::Go);
        assert_eq!(quiet_step(ms(100), false, ms(0)), Quiet::Wait, "the user just moved");
        assert_eq!(quiet_step(ms(5000), true, ms(200)), Quiet::Wait, "a button or modifier is held");
        assert_eq!(quiet_step(ms(0), true, MAX_WAIT), Quiet::Go, "after 3 s Foxy tries anyway");
    }

    #[test]
    fn the_users_window_comes_back_only_when_foxy_took_it() {
        let (user, work, dialog) = (0x10, Some(0x20), Some(0x30));
        assert!(give_back(0x10, false, work, 0x20, None), "Foxy brought his window forward");
        assert!(give_back(0x10, false, work, 0x30, dialog), "the action opened a dialog in front");
        assert!(!give_back(0x10, false, work, 0x40, None), "the user picked another window meanwhile");
        assert!(!give_back(0x10, false, work, user, None), "already in front");
        assert!(!give_back(0x20, false, work, 0x20, None), "the user was watching Foxy's window");
        assert!(!give_back(0x10, true, work, 0x20, None), "Foxy's own chat was in front");
        assert!(!give_back(0, false, work, 0x20, None), "nothing was in front");
        assert!(give_back(0x10, false, work, 0, None), "Windows was still switching to Foxy's window");
    }

    #[test]
    fn interrupted_downcasts_through_anyhow() {
        let err: anyhow::Error = Interrupted.into();
        assert!(err.downcast_ref::<Interrupted>().is_some());
        assert!(err.to_string().contains("gave them back"));
    }
}
