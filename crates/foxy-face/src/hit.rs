//! When may Foxy's on-screen pieces (the fox himself, his bubble) take a click?
//!
//! They sit at the screen's edge, right where Foxy may have to click himself (a scrollbar, a window's close
//! button). So they only catch clicks while that can never get in his way:
//!
//! - idle (no task): always;
//! - during a task with his own pointer (the shared cursor): unless that pointer is near the piece, or headed
//!   there. A click by the user on the fox is a click on Foxy's own window, which never stops the task;
//! - during a task where he drives the user's real pointer: never (his clicks would land on the fox).

use std::sync::atomic::{AtomicBool, Ordering};

use foxy_core::Rect;

static BUSY: AtomicBool = AtomicBool::new(false);

/// A task is running (set from `FaceCmd::Busy`).
pub fn set_busy(on: bool) {
    BUSY.store(on, Ordering::SeqCst);
}

pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

/// May the piece at `rect` (screen pixels) take clicks now? `margin`: how close Foxy's pointer may come.
pub fn may_take_clicks(rect: Rect, margin: i32) -> bool {
    let near = |p: (i32, i32)| {
        p.0 >= rect.x - margin && p.0 < rect.x + rect.w + margin && p.1 >= rect.y - margin && p.1 < rect.y + rect.h + margin
    };
    let pointer = foxy_core::ghost::frame().map(|f| (f.x, f.y));
    allowed(busy(), foxy_core::ghost::enabled(), pointer.is_some_and(near) || foxy_core::ghost::target().is_some_and(near))
}

/// Pure: the rule above.
fn allowed(busy: bool, own_pointer: bool, pointer_near: bool) -> bool {
    !busy || (own_pointer && !pointer_near)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fox_never_gets_in_the_way_of_foxys_own_clicks() {
        assert!(allowed(false, false, true), "idle: always");
        assert!(allowed(true, true, false), "his own pointer is elsewhere");
        assert!(!allowed(true, true, true), "his pointer is near or headed there");
        assert!(!allowed(true, false, false), "he drives the real pointer");
    }
}
