//! What Foxy shows without acting (Guide mode): marks drawn on a transparent, click-through overlay above every
//! window. "How do I…?" gets an answer by pointing: Foxy circles the button, draws an arrow to it, highlights an
//! area or sketches strokes, with a short label, and never clicks.
//!
//! The agent adds marks here; `foxy-face` draws them (its ink overlay thread blocks in [`wait_change`], so it
//! costs nothing while there is nothing to show). Marks expire on their own after a while, or are cleared.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::Rect;

/// Longest time a mark may stay on screen.
pub const MAX_TTL: Duration = Duration::from_secs(120);

/// One mark, in physical screen pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    /// Foxy's pointer resting at a point, with a label next to it.
    Point { at: (i32, i32), label: String },
    /// A ring around a point.
    Circle { center: (i32, i32), radius: i32, label: String },
    /// An arrow from one point to another (the head at `to`).
    Arrow { from: (i32, i32), to: (i32, i32), label: String },
    /// A translucent box over an area.
    Highlight { rect: Rect, label: String },
    /// A freehand or vector stroke (Foxy Ink drawn on the overlay instead of in an app).
    Stroke { points: Vec<(i32, i32)> },
}

impl Mark {
    /// Where the mark is, roughly, for placing its label and keeping it on screen.
    pub fn anchor(&self) -> (i32, i32) {
        match self {
            Mark::Point { at, .. } => *at,
            Mark::Circle { center, radius, .. } => (center.0 + radius, center.1 + radius),
            Mark::Arrow { to, .. } => *to,
            Mark::Highlight { rect, .. } => (rect.x + rect.w, rect.y + rect.h),
            Mark::Stroke { points } => points.last().copied().unwrap_or_default(),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Mark::Point { label, .. } | Mark::Circle { label, .. } | Mark::Arrow { label, .. } | Mark::Highlight { label, .. } => label,
            Mark::Stroke { .. } => "",
        }
    }
}

struct Board {
    marks: Vec<(Mark, Instant)>,
    version: u64,
}

static BOARD: Mutex<Board> = Mutex::new(Board { marks: Vec::new(), version: 0 });
static CHANGED: Condvar = Condvar::new();

fn board() -> std::sync::MutexGuard<'static, Board> {
    BOARD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Shows `marks` for `ttl` (at most [`MAX_TTL`]), on top of what is already shown.
pub fn add(marks: Vec<Mark>, ttl: Duration) {
    let until = Instant::now() + ttl.min(MAX_TTL);
    let mut b = board();
    b.marks.extend(marks.into_iter().map(|m| (m, until)));
    b.version += 1;
    CHANGED.notify_all();
}

/// Removes every mark.
pub fn clear() {
    let mut b = board();
    if !b.marks.is_empty() {
        b.marks.clear();
        b.version += 1;
        CHANGED.notify_all();
    }
}

/// The marks on screen now (expired ones are dropped) and the board's version.
pub fn current() -> (u64, Vec<Mark>) {
    let now = Instant::now();
    let mut b = board();
    let before = b.marks.len();
    b.marks.retain(|(_, until)| *until > now);
    if b.marks.len() != before {
        b.version += 1;
    }
    (b.version, b.marks.iter().map(|(m, _)| m.clone()).collect())
}

/// Blocks until the board differs from `version`, the next mark expires, or `timeout` passes. Returns the
/// version now.
pub fn wait_change(version: u64, timeout: Duration) -> u64 {
    let start = Instant::now();
    let mut b = board();
    loop {
        if b.version != version {
            return b.version;
        }
        let now = Instant::now();
        let next_expiry = b.marks.iter().map(|(_, u)| *u).min();
        if next_expiry.is_some_and(|u| u <= now) {
            drop(b);
            return current().0;
        }
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            return b.version;
        }
        let wait = next_expiry.map_or(left, |u| (u - now).min(left));
        b = CHANGED.wait_timeout(b, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_come_and_go() {
        // The only test touching the board.
        clear();
        let (v0, none) = current();
        assert!(none.is_empty());
        add(vec![Mark::Point { at: (10, 20), label: "Here".into() }], Duration::from_millis(80));
        let (v1, marks) = current();
        assert!(v1 > v0 && marks.len() == 1 && marks[0].label() == "Here");
        // A waiter wakes up when something changes.
        let waiter = std::thread::spawn(move || wait_change(v1, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(20));
        add(vec![Mark::Arrow { from: (0, 0), to: (5, 5), label: String::new() }], Duration::from_secs(60));
        assert!(waiter.join().unwrap() > v1);
        // The short-lived mark expires; the waiter is woken by the expiry too.
        let (v2, _) = current();
        let woke = wait_change(v2, Duration::from_secs(5));
        let (_, left) = current();
        assert!(woke >= v2 && left.len() == 1 && matches!(left[0], Mark::Arrow { .. }));
        clear();
        assert!(current().1.is_empty());
        assert_eq!(Mark::Circle { center: (5, 5), radius: 3, label: "x".into() }.anchor(), (8, 8));
    }
}
