//! Foxy's own pointer: moves the orange arrow the face draws ([`foxy_core::ghost`]), never the user's mouse.

use std::sync::atomic::AtomicBool;

use anyhow::Result;

use crate::input::pause;

/// Glides Foxy's pointer to (x, y) and returns once it has arrived (150-350 ms; at once when it is hidden).
pub fn glide(x: i32, y: i32, cancel: &AtomicBool) -> Result<()> {
    let d = foxy_core::ghost::glide_to((x, y));
    pause(d.as_millis() as u64, cancel)
}

/// Shows a click of Foxy's pointer (a ripple) where it is.
pub fn tap() {
    foxy_core::ghost::press();
}
