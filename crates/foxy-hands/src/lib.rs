//! foxy-hands: what Foxy does with the mouse and keyboard.
//!
//! Every real event is injected with `SendInput` and tagged with [`foxy_core::INPUT_TAG`] in `dwExtraInfo`, so
//! the takeover watcher can tell Foxy's input from the user's. Every action checks its `cancel` flag before each
//! event and returns [`Cancelled`] as soon as it is set; held buttons and keys are released first.
//!
//! With the shared cursor Foxy mostly leaves the real input alone: [`ghost`] moves his own pointer, [`post`]
//! acts on classic controls of a background window with messages, and [`borrow`] takes the real mouse and
//! keyboard only for a moment when nothing else works, giving them back right after.
//!
//! Coordinates are physical pixels on the virtual desktop (the app is per-monitor DPI aware v2).

pub mod art;
pub mod borrow;
pub mod clipboard;
mod focus;
pub mod ghost;
pub mod ink;
pub mod paint;
pub mod pen;
mod input;
mod keys;
mod launch;
mod mouse;
pub mod picture;
pub mod post;
pub mod stroke;
mod typing;
mod window;

use std::fmt;

pub use borrow::{Borrowed, HeldDown, Interrupted, borrow, held_key};
pub use focus::{
    find_window, focus_by_title, focus_window, foreground_top, foreground_window, is_window, modal_dialog, owner_window,
    show_in_background, top_windows, window_process_id,
};
pub use keys::{KeyKind, hold_keys, key_kind, press_keys, press_keys_into};
pub use input::FocusLost;
pub use launch::launch;
pub use mouse::{Modifier, click, click_now, click_with, drag, move_to, scroll, scroll_now};
pub use typing::{Typing, type_resumable, type_scancodes, type_text, type_text_into, type_text_into_with};
pub use window::{Placement, Snap, place_window, window_rect};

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
