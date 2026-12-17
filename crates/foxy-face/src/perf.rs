//! Frame statistics for the animation benchmark (`examples/anim_bench.rs`). Off by default: then a frame costs one
//! relaxed atomic load here. When on, every presented frame of the animated surfaces records when it was presented
//! and how long it took to draw.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// One presented frame.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    /// "lane" (the fox at the edge) or "bubble".
    pub surface: &'static str,
    /// When the frame was handed to the window manager.
    pub at: Instant,
    /// Time spent drawing and presenting it.
    pub draw: Duration,
}

static ON: AtomicBool = AtomicBool::new(false);
static FRAMES: Mutex<Vec<Frame>> = Mutex::new(Vec::new());

/// Start (true) or stop (false) recording frames.
pub fn record(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

/// The frames recorded so far, oldest first; the record is emptied.
pub fn take() -> Vec<Frame> {
    FRAMES.lock().map(|mut f| std::mem::take(&mut *f)).unwrap_or_default()
}

/// Note a frame of `surface` whose drawing started at `started`.
pub(crate) fn frame(surface: &'static str, started: Instant) {
    if ON.load(Ordering::Relaxed) {
        let at = Instant::now();
        if let Ok(mut f) = FRAMES.lock() {
            f.push(Frame { surface, at, draw: at - started });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_only_when_on() {
        frame("lane", Instant::now());
        record(true);
        frame("lane", Instant::now());
        record(false);
        let f = take();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].surface, "lane");
        assert!(take().is_empty());
    }
}
