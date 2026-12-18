//! Pressed-button motion: drawing strokes, drags (sliders, drag-and-drop, selections, resizing), long presses,
//! holding a button, hovering and the horizontal wheel.
//!
//! Every move is one absolute `SendInput` event at an exact pixel, paced so the app sees each intermediate
//! `WM_MOUSEMOVE` (Paint and canvases join consecutive positions with line segments, drag-and-drop needs
//! movement past the drag threshold, and drop targets need a moment of hovering). Buttons and modifiers that went
//! down are always released, also when the action is cancelled midway.
//!
//! These run "now", without a visible glide: with the shared cursor they happen inside a short borrow of the
//! real mouse while Foxy's own pointer shows the motion (the `trace` callback gets every point).

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_HWHEEL;

use crate::Button;
use crate::input::{FineTimer, check, mouse, pause, send, virtual_screen, vk_event};
use crate::ink::{self, Pt, Speed};
use crate::mouse::{Modifier, button_flags, move_abs};

/// How long a drag hovers over its target before releasing, so drop targets register the drag.
const DROP_HOVER_MS: u64 = 120;
/// How far the first move of a drag goes, past Windows' drag threshold (4 px by default), before the glide.
const DRAG_NUDGE_PX: f64 = 6.0;

/// Sleeps until `due` (cancellable).
fn until(due: Instant, cancel: &AtomicBool) -> Result<()> {
    let now = Instant::now();
    if due > now {
        pause((due - now).as_millis() as u64, cancel)?;
        // pause() works in whole milliseconds; finish the last fraction.
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
    }
    check(cancel)
}

/// Holds `mods` and `button` down for `body`, then releases them in reverse whatever happened.
fn holding<T>(button: Button, mods: &[Modifier], cancel: &AtomicBool, body: impl FnOnce() -> Result<T>) -> Result<T> {
    let (down, up) = button_flags(button);
    let mut pressed: Vec<Modifier> = Vec::with_capacity(mods.len());
    let started = (|| {
        for &m in mods {
            check(cancel)?;
            send(&[vk_event(m.vk(), false, false)])?;
            pressed.push(m);
        }
        check(cancel)?;
        send(&[mouse(down, 0, 0, 0)])
    })();
    let result = started.and_then(|_| {
        let r = body();
        // The button is down: release it whatever the body did.
        let released = send(&[mouse(up, 0, 0, 0)]);
        r.and_then(|v| released.map(|_| v))
    });
    for m in pressed.iter().rev() {
        let _ = send(&[vk_event(m.vk(), false, true)]);
    }
    result
}

/// Draws one stroke: move to its first point, press, move through every point (`speed.step_px` apart at most,
/// one event per `speed.step_ms`), release. A single point is a dot. `trace` gets each point and whether the
/// button is down.
pub fn stroke(
    points: &[Pt],
    button: Button,
    mods: &[Modifier],
    speed: Speed,
    cancel: &AtomicBool,
    trace: &mut dyn FnMut((i32, i32), bool),
) -> Result<()> {
    let path = ink::pixels(&ink::densify(points, speed.step_px));
    let Some(&first) = path.first() else { return Ok(()) };
    let vs = virtual_screen();
    let _timer = FineTimer::new();
    check(cancel)?;
    move_abs(first.0, first.1, vs)?;
    trace(first, false);
    pause(speed.settle_ms / 2 + 2, cancel)?;
    holding(button, mods, cancel, || {
        pause(speed.settle_ms, cancel)?;
        let start = Instant::now();
        for (i, &p) in path.iter().enumerate().skip(1) {
            until(start + Duration::from_millis(speed.step_ms * i as u64), cancel)?;
            move_abs(p.0, p.1, vs)?;
            trace(p, true);
        }
        if path.len() == 1 {
            // A dot: nudge one pixel and back, which some apps need to paint anything.
            move_abs(first.0 + 1, first.1, vs)?;
            std::thread::sleep(Duration::from_millis(speed.step_ms.max(2)));
            move_abs(first.0, first.1, vs)?;
        }
        pause(speed.settle_ms, cancel)
    })?;
    trace(*path.last().expect("not empty"), false);
    Ok(())
}

/// Draws one pixel-exact stroke through every point of `points` (screen pixels, joined by straight lines by the
/// app): press at the first, then the moves `batch` at a time in one `SendInput` each, `gap_ms` apart, release.
/// For paint apps that join every mouse event (Paint), where a dense path must not be thinned out.
pub fn stroke_points(
    points: &[(i32, i32)],
    batch: usize,
    gap_ms: u64,
    cancel: &AtomicBool,
    trace: &mut dyn FnMut((i32, i32), bool),
) -> Result<()> {
    let Some(&first) = points.first() else { return Ok(()) };
    let vs = virtual_screen();
    let _timer = FineTimer::new();
    check(cancel)?;
    move_abs(first.0, first.1, vs)?;
    trace(first, false);
    pause(4, cancel)?;
    holding(Button::Left, &[], cancel, || {
        pause(6, cancel)?;
        let start = Instant::now();
        for (i, chunk) in points[1..].chunks(batch.max(1)).enumerate() {
            until(start + Duration::from_millis(gap_ms * i as u64), cancel)?;
            let moves: Vec<_> = chunk
                .iter()
                .map(|&(x, y)| {
                    let (nx, ny) = crate::input::normalize(x, y, vs);
                    mouse(windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MOVE | windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_ABSOLUTE | windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)
                })
                .collect();
            send(&moves)?;
            if let Some(&last) = chunk.last() {
                trace(last, true);
            }
        }
        if points.len() == 1 {
            move_abs(first.0 + 1, first.1, vs)?;
            std::thread::sleep(Duration::from_millis(2));
            move_abs(first.0, first.1, vs)?;
        }
        pause(6, cancel)
    })?;
    trace(*points.last().expect("not empty"), false);
    Ok(())
}

/// How a drag moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragStyle {
    /// Shortest and longest glide while the button is down, and milliseconds per pixel in between.
    pub min_ms: f64,
    pub max_ms: f64,
    pub ms_per_px: f64,
    /// Hold still this long after pressing (long-press drags, e.g. reordering tiles), at least 40 ms.
    pub hold_ms: u64,
}

impl DragStyle {
    /// "fast" (game pieces, sliders), "normal" (default) or "slow" (drag-and-drop between apps).
    pub fn named(name: &str, hold_ms: u64) -> DragStyle {
        let (min_ms, max_ms, ms_per_px) = match name.trim().to_ascii_lowercase().as_str() {
            "fast" | "quick" => (80.0, 260.0, 0.25),
            "slow" | "careful" => (300.0, 1400.0, 1.2),
            _ => (150.0, 650.0, 0.55),
        };
        DragStyle { min_ms, max_ms, ms_per_px, hold_ms: hold_ms.max(40) }
    }
}

/// Presses `button` at the first point, glides slow-fast-slow through the others to the last one, hovers there a
/// moment and releases: a real drag that sliders, drag-and-drop, selection rectangles, window edges and game
/// pieces all accept. `trace` gets each point.
pub fn drag_path(
    points: &[(i32, i32)],
    button: Button,
    mods: &[Modifier],
    style: DragStyle,
    cancel: &AtomicBool,
    trace: &mut dyn FnMut((i32, i32), bool),
) -> Result<()> {
    let Some(&from) = points.first() else { return Ok(()) };
    let pts: Vec<Pt> = points.iter().map(|&(x, y)| (x as f64, y as f64)).collect();
    let timeline = ink::drag_timeline(&pts, style.min_ms, style.max_ms, style.ms_per_px, 8.0);
    let vs = virtual_screen();
    let _timer = FineTimer::new();
    check(cancel)?;
    move_abs(from.0, from.1, vs)?;
    trace(from, false);
    pause(12, cancel)?;
    holding(button, mods, cancel, || {
        let moved = drag_moves(points, &pts, &timeline, style, cancel, trace);
        if moved.is_err() {
            // Stopped midway (Stop, the user's hand on the mouse): carry the item back where it came from before
            // the button goes up, so nothing is dropped on whatever happened to be under the pointer.
            back_to_start(from, vs, trace);
        }
        moved
    })?;
    trace(*points.last().expect("not empty"), false);
    Ok(())
}

/// Puts a dragged item back: the pointer returns to `from` (in a few steps, so the app follows) before release.
fn back_to_start(from: (i32, i32), vs: foxy_core::Rect, trace: &mut dyn FnMut((i32, i32), bool)) {
    let (x, y) = crate::input::cursor_pos().unwrap_or(from);
    for i in 1..=4 {
        let f = i as f64 / 4.0;
        let p = ((x as f64 + (from.0 - x) as f64 * f).round() as i32, (y as f64 + (from.1 - y) as f64 * f).round() as i32);
        let _ = move_abs(p.0, p.1, vs);
        trace(p, true);
        std::thread::sleep(Duration::from_millis(12));
    }
    std::thread::sleep(Duration::from_millis(40));
}

/// The moves of a drag while the button is down (see [`drag_path`]).
fn drag_moves(
    points: &[(i32, i32)],
    pts: &[Pt],
    timeline: &[(Pt, f64)],
    style: DragStyle,
    cancel: &AtomicBool,
    trace: &mut dyn FnMut((i32, i32), bool),
) -> Result<()> {
    let vs = virtual_screen();
    let from = points[0];
    {
        pause(style.hold_ms, cancel)?;
        // A first small step in the direction of travel starts the app's drag (past the drag threshold).
        if let Some(&(next, _)) = timeline.iter().find(|(p, _)| ((p.0 - pts[0].0).hypot(p.1 - pts[0].1)) >= DRAG_NUDGE_PX) {
            let (dx, dy) = (next.0 - pts[0].0, next.1 - pts[0].1);
            let d = dx.hypot(dy).max(1e-9);
            let nudge = ((pts[0].0 + dx / d * DRAG_NUDGE_PX).round() as i32, (pts[0].1 + dy / d * DRAG_NUDGE_PX).round() as i32);
            move_abs(nudge.0, nudge.1, vs)?;
            trace(nudge, true);
            pause(30, cancel)?;
        }
        let start = Instant::now();
        let mut last = from;
        for &(p, t) in timeline {
            until(start + Duration::from_secs_f64(t / 1000.0), cancel)?;
            let q = (p.0.round() as i32, p.1.round() as i32);
            if q != last {
                move_abs(q.0, q.1, vs)?;
                trace(q, true);
                last = q;
            }
        }
        // Hover on the target so drop targets see the drag arrive, with one last 1 px wiggle back onto it.
        let to = *points.last().expect("not empty");
        move_abs(to.0, to.1, vs)?;
        pause(DROP_HOVER_MS / 2, cancel)?;
        move_abs(to.0 + 1, to.1, vs)?;
        std::thread::sleep(Duration::from_millis(8));
        move_abs(to.0, to.1, vs)?;
        pause(DROP_HOVER_MS / 2, cancel)
    }
}

/// Presses `button` at (x, y) and holds it `ms` milliseconds (a long press), holding `mods`.
pub fn long_press(x: i32, y: i32, button: Button, mods: &[Modifier], ms: u64, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    move_abs(x, y, virtual_screen())?;
    pause(10, cancel)?;
    holding(button, mods, cancel, || pause(ms.clamp(10, 10_000), cancel))
}

/// Moves the real pointer to (x, y) and rests there `ms` milliseconds so tooltips and hover menus open.
pub fn hover_now(x: i32, y: i32, ms: u64, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    let vs = virtual_screen();
    // Arrive with a small final move: some apps only react to motion, not to a jump.
    move_abs(x - 3, y - 2, vs)?;
    std::thread::sleep(Duration::from_millis(10));
    move_abs(x, y, vs)?;
    pause(ms.min(10_000), cancel)
}

/// Turns the horizontal wheel at (x, y), `notches` times (positive scrolls right).
pub fn hscroll_now(x: i32, y: i32, notches: i32, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    move_abs(x, y, virtual_screen())?;
    let delta: i32 = if notches > 0 { 120 } else { -120 };
    for i in 0..notches.unsigned_abs() {
        if i > 0 {
            pause(40, cancel)?;
        }
        check(cancel)?;
        send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, delta as u32)])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_styles_scale_with_their_names() {
        let (f, n, s) = (DragStyle::named("fast", 0), DragStyle::named("", 0), DragStyle::named("slow", 500));
        assert!(f.max_ms < n.max_ms && n.max_ms < s.max_ms);
        assert_eq!(f.hold_ms, 40, "a short hold always, so the press registers");
        assert_eq!(s.hold_ms, 500);
    }

    #[test]
    fn nothing_to_do_for_empty_paths() {
        let flag = AtomicBool::new(false);
        let mut seen = 0;
        assert!(stroke(&[], Button::Left, &[], Speed::named("fast"), &flag, &mut |_, _| seen += 1).is_ok());
        assert!(drag_path(&[], Button::Left, &[], DragStyle::named("fast", 0), &flag, &mut |_, _| seen += 1).is_ok());
        assert_eq!(seen, 0);
    }

    #[test]
    fn cancelled_before_any_event() {
        let flag = AtomicBool::new(true);
        let mut seen = 0;
        let r = stroke(&[(0.0, 0.0), (10.0, 0.0)], Button::Left, &[], Speed::named("fast"), &flag, &mut |_, _| seen += 1);
        assert!(r.unwrap_err().downcast_ref::<crate::Cancelled>().is_some());
        assert_eq!(seen, 0, "no event was sent");
    }
}
