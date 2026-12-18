//! Foxy's own pointer: moves the orange arrow the face draws ([`foxy_core::ghost`]), never the user's mouse.
//!
//! Only actions that really use the mouse (a real click, drag, stroke, hover or wheel at a point) call these:
//! the pointer appears for them and fades out a moment after the last one ([`release`]). Typing, keys and UI
//! Automation never show it.

use std::sync::atomic::AtomicBool;

use anyhow::Result;

use crate::input::pause;

/// Brings Foxy's pointer out (fading in when it was hidden), glides it to (x, y) and returns once it has arrived
/// (150-350 ms).
pub fn glide(x: i32, y: i32, cancel: &AtomicBool) -> Result<()> {
    foxy_core::ghost::appear((x, y));
    let d = foxy_core::ghost::glide_to((x, y));
    pause(d.as_millis() as u64, cancel)
}

/// Shows a click of Foxy's pointer (a ripple) where it is.
pub fn tap() {
    foxy_core::ghost::press();
}

/// Puts the pointer on (x, y) at once: it follows a stroke or a drag point by point (appearing if it was hidden).
pub fn follow(x: i32, y: i32) {
    foxy_core::ghost::appear((x, y));
    foxy_core::ghost::jump((x, y));
}

/// The pointer action is over: the pointer lingers a moment, then fades out unless another one comes.
pub fn release() {
    foxy_core::ghost::linger();
}
