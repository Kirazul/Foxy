//! foxy-hands: what Foxy does with the real mouse and keyboard.
//!
//! Every event is injected with `SendInput` and tagged with [`foxy_core::INPUT_TAG`] in `dwExtraInfo`, so the
//! takeover watcher can tell Foxy's input from the user's. Every action checks its `cancel` flag before each
//! event and returns [`Cancelled`] as soon as it is set; held buttons and keys are released first.
//!
//! Coordinates are physical pixels on the virtual desktop (the app is per-monitor DPI aware v2).

mod focus;
mod input;
mod keys;
mod launch;
mod mouse;
mod typing;

use std::fmt;

pub use focus::{focus_by_title, focus_window, foreground_window, window_process_id};
pub use keys::{press_keys, press_keys_into};
pub use launch::launch;
pub use mouse::{click, drag, move_to, scroll};
pub use typing::{type_text, type_text_into};

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// The error an action returns when its cancel flag was set (the user took over or pressed Stop).
///
/// Callers check for it with `err.downcast_ref::<Cancelled>()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled: the user took over")
    }
}

impl std::error::Error for Cancelled {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_downcasts_through_anyhow() {
        let err: anyhow::Error = Cancelled.into();
        assert!(err.downcast_ref::<Cancelled>().is_some());
        assert_eq!(err.to_string(), "cancelled: the user took over");
    }
}
