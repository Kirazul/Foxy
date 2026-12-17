//! Visible, human-like mouse: curved paths with slow-fast-slow timing, clicks, drags and wheel.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL,
};

use crate::Button;
use windows::Win32::UI::Input::KeyboardAndMouse::INPUT;

use crate::input::{
    FineTimer, check, cursor_pos, mouse, normalize, pause, random, random_between, send, virtual_screen, vk_event,
};

/// Time between path points.
const STEP_MS: f64 = 8.0;
/// One wheel notch.
const WHEEL_DELTA: i32 = 120;
/// Gap between the clicks of a double (or triple) click.
const MULTI_CLICK_GAP_MS: u64 = 80;

/// Moves the cursor to (x, y) along a visible, human-like curve.
pub fn move_to(x: i32, y: i32, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    let vs = virtual_screen();
    let target = (x.clamp(vs.x, vs.x + vs.w - 1), y.clamp(vs.y, vs.y + vs.h - 1));
    let from = cursor_pos().unwrap_or(target);
    let side = if random() < 0.5 { -1.0 } else { 1.0 };
    let points = plan_path(from, target, side, STEP_MS);

    let _timer = FineTimer::new();
    let start = Instant::now();
    let mut last = from;
    for p in &points {
        let due = start + Duration::from_secs_f64(p.t_ms / 1000.0);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        check(cancel)?;
        if (p.x, p.y) != last {
            move_abs(p.x, p.y, vs)?;
            last = (p.x, p.y);
        }
    }
    // Land exactly: one correction if Windows rounded (or the user nudged) us off target.
    if cursor_pos().is_some_and(|c| c != target) {
        check(cancel)?;
        move_abs(target.0, target.1, vs)?;
    }
    Ok(())
}

/// Moves to (x, y) and clicks `count` times (2 = double-click).
pub fn click(x: i32, y: i32, button: Button, count: u8, cancel: &AtomicBool) -> Result<()> {
    click_with(x, y, button, count, &[], cancel)
}

/// Like [`click`], holding `mods` (ctrl+click opens a link in a new tab, shift+click selects a range). With
/// modifiers each click is one `SendInput` batch (modifiers down, button down and up, modifiers up), so a
/// modifier can never stay stuck.
pub fn click_with(x: i32, y: i32, button: Button, count: u8, mods: &[Modifier], cancel: &AtomicBool) -> Result<()> {
    move_to(x, y, cancel)?;
    press_button(button, count, mods, true, cancel)
}

/// Clicks at (x, y) at once, without a visible path: for a borrowed mouse, where Foxy's own pointer shows the
/// motion and the user's pointer goes back right after.
pub fn click_now(x: i32, y: i32, button: Button, count: u8, mods: &[Modifier], cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    move_abs(x, y, virtual_screen())?;
    press_button(button, count, mods, false, cancel)
}

/// Turns the wheel at (x, y) at once (see [`click_now`]), `notches` times (positive scrolls down).
pub fn scroll_now(x: i32, y: i32, notches: i32, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    move_abs(x, y, virtual_screen())?;
    wheel(notches, cancel)
}

/// `count` clicks where the cursor is. `human` holds each click 30-60 ms; otherwise a click is a single batch.
fn press_button(button: Button, count: u8, mods: &[Modifier], human: bool, cancel: &AtomicBool) -> Result<()> {
    let (down, up) = button_flags(button);
    for i in 0..count.max(1) {
        if i > 0 {
            pause(MULTI_CLICK_GAP_MS, cancel)?;
        }
        check(cancel)?;
        if !mods.is_empty() || !human {
            send(&click_batch(down, up, mods))?;
            continue;
        }
        send(&[mouse(down, 0, 0, 0)])?;
        // The button is down: release it even if cancelled while holding.
        let held = pause(random_between(30, 60), cancel);
        send(&[mouse(up, 0, 0, 0)])?;
        held?;
    }
    Ok(())
}

/// Modifiers down, button down and up, modifiers up (in reverse), as one batch of tagged events.
pub(crate) fn click_batch(down: MOUSE_EVENT_FLAGS, up: MOUSE_EVENT_FLAGS, mods: &[Modifier]) -> Vec<INPUT> {
    let mut events: Vec<INPUT> = mods.iter().map(|m| vk_event(m.vk(), false, false)).collect();
    events.push(mouse(down, 0, 0, 0));
    events.push(mouse(up, 0, 0, 0));
    events.extend(mods.iter().rev().map(|m| vk_event(m.vk(), false, true)));
    events
}

/// A key held during a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
}

impl Modifier {
    fn vk(self) -> u16 {
        match self {
            Modifier::Shift => 0x10,
            Modifier::Ctrl => 0x11,
            Modifier::Alt => 0x12,
        }
    }

    /// "ctrl", "shift+ctrl", "Alt": each named once. Anything else is an error that names the bad part.
    pub fn parse(s: &str) -> Result<Vec<Modifier>> {
        let mut out = Vec::new();
        for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            let m = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => Modifier::Ctrl,
                "shift" => Modifier::Shift,
                "alt" => Modifier::Alt,
                _ => anyhow::bail!("unknown modifier '{part}': use ctrl, shift or alt (e.g. \"ctrl+shift\")"),
            };
            if !out.contains(&m) {
                out.push(m);
            }
        }
        Ok(out)
    }
}

/// Presses the left button at `from`, moves to `to` and releases.
pub fn drag(from: (i32, i32), to: (i32, i32), cancel: &AtomicBool) -> Result<()> {
    move_to(from.0, from.1, cancel)?;
    check(cancel)?;
    send(&[mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)])?;
    // From here the button is held: always release it, then report what happened.
    let moved = pause(90, cancel).and_then(|_| move_to(to.0, to.1, cancel)).and_then(|_| pause(90, cancel));
    send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)])?;
    moved
}

/// Moves to (x, y) and turns the wheel `notches` times (positive scrolls down), 40 ms apart.
pub fn scroll(x: i32, y: i32, notches: i32, cancel: &AtomicBool) -> Result<()> {
    move_to(x, y, cancel)?;
    wheel(notches, cancel)
}

fn wheel(notches: i32, cancel: &AtomicBool) -> Result<()> {
    let delta = if notches > 0 { -WHEEL_DELTA } else { WHEEL_DELTA };
    for i in 0..notches.unsigned_abs() {
        if i > 0 {
            pause(40, cancel)?;
        }
        check(cancel)?;
        send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, delta as u32)])?;
    }
    Ok(())
}

pub(crate) fn move_abs(x: i32, y: i32, vs: foxy_core::Rect) -> Result<()> {
    let (nx, ny) = normalize(x, y, vs);
    send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)])
}

fn button_flags(b: Button) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match b {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

/// One point of a planned path, `t_ms` after the start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PathPoint {
    pub x: i32,
    pub y: i32,
    pub t_ms: f64,
}

/// Motion time for a distance: 110 + 80·log2(1 + d/40) ms, clamped to 110..420 (the cap is reached at ~550 px).
/// Quick enough for an agent while the curve and easing stay visible.
pub(crate) fn duration_ms(distance: f64) -> f64 {
    (110.0 + 80.0 * (1.0 + distance.max(0.0) / 40.0).log2()).clamp(110.0, 420.0)
}

/// Slow-fast-slow cubic easing on 0..=1.
pub(crate) fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// Control point of the quadratic Bézier: the midpoint pushed sideways by min(80, 0.18·d), to `side` (±1).
pub(crate) fn control_point(from: (f64, f64), to: (f64, f64), side: f64) -> (f64, f64) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let d = dx.hypot(dy);
    let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    if d < 1e-9 {
        return mid;
    }
    let bend = (d * 0.18).min(80.0) * side;
    (mid.0 - dy / d * bend, mid.1 + dx / d * bend)
}

/// The whole path from `from` to `to`, one point per `step_ms`, ending exactly on `to`.
pub(crate) fn plan_path(from: (i32, i32), to: (i32, i32), side: f64, step_ms: f64) -> Vec<PathPoint> {
    let (p0, p2) = ((from.0 as f64, from.1 as f64), (to.0 as f64, to.1 as f64));
    let d = (p2.0 - p0.0).hypot(p2.1 - p0.1);
    if d < 2.0 {
        return vec![PathPoint { x: to.0, y: to.1, t_ms: 0.0 }];
    }
    let p1 = control_point(p0, p2, side);
    let total = duration_ms(d);
    let steps = (total / step_ms).ceil().max(1.0) as usize;
    let mut out = Vec::with_capacity(steps);
    for i in 1..=steps {
        let s = i as f64 / steps as f64;
        let t = ease(s);
        let u = 1.0 - t;
        let x = u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0;
        let y = u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1;
        out.push(PathPoint { x: x.round() as i32, y: y.round() as i32, t_ms: s * total });
    }
    if let Some(last) = out.last_mut() {
        (last.x, last.y) = to;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_grows_with_distance_and_is_clamped() {
        assert_eq!(duration_ms(0.0), 110.0);
        assert!(duration_ms(400.0) > duration_ms(100.0));
        assert!((duration_ms(40.0) - 190.0).abs() < 1e-9);
        assert!((duration_ms(120.0) - 270.0).abs() < 1e-9);
        assert!(duration_ms(500.0) < 420.0);
        assert_eq!(duration_ms(600.0), 420.0);
        assert_eq!(duration_ms(1e9), 420.0);
    }

    #[test]
    fn typical_moves_are_fast() {
        // 100 px ~254 ms, 300 px ~355 ms, a full-HD diagonal 420 ms (was 680-900 ms).
        assert!((250.0..260.0).contains(&duration_ms(100.0)));
        assert!((350.0..360.0).contains(&duration_ms(300.0)));
        assert_eq!(duration_ms(2203.0), 420.0);
    }

    #[test]
    fn easing_is_slow_fast_slow() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-12);
        // Small steps at the ends, big in the middle.
        let start = ease(0.1) - ease(0.0);
        let middle = ease(0.55) - ease(0.45);
        let end = ease(1.0) - ease(0.9);
        assert!(middle > 5.0 * start && middle > 5.0 * end);
    }

    #[test]
    fn control_point_bends_sideways_by_capped_amount() {
        let (cx, cy) = control_point((0.0, 0.0), (100.0, 0.0), 1.0);
        assert!((cx - 50.0).abs() < 1e-9 && (cy - 18.0).abs() < 1e-9);
        let (_, cy) = control_point((0.0, 0.0), (1000.0, 0.0), -1.0);
        assert!((cy + 80.0).abs() < 1e-9);
    }

    #[test]
    fn path_ends_exactly_on_target_with_monotonic_time() {
        let path = plan_path((10, 10), (813, 477), 1.0, 8.0);
        let last = path.last().unwrap();
        assert_eq!((last.x, last.y), (813, 477));
        assert!((last.t_ms - duration_ms(((803f64).powi(2) + (467f64).powi(2)).sqrt())).abs() < 1e-6);
        assert!(path.windows(2).all(|w| w[1].t_ms > w[0].t_ms));
        assert!(path.len() > 50);
        // The path curves: some point is off the straight line.
        let off_line = path.iter().any(|p| {
            let cross = (813.0 - 10.0) * (p.y as f64 - 10.0) - (477.0 - 10.0) * (p.x as f64 - 10.0);
            cross.abs() / 934.0 > 20.0
        });
        assert!(off_line);
    }

    #[test]
    fn modifier_clicks_are_one_balanced_batch() {
        let mods = Modifier::parse("ctrl+Shift").unwrap();
        assert_eq!(mods, vec![Modifier::Ctrl, Modifier::Shift]);
        let batch = click_batch(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, &mods);
        assert_eq!(batch.len(), 6);
        // SAFETY: reading the members of events we built, by their type.
        let keys: Vec<(u16, bool)> = batch
            .iter()
            .filter(|e| e.r#type == windows::Win32::UI::Input::KeyboardAndMouse::INPUT_KEYBOARD)
            .map(|e| unsafe { (e.Anonymous.ki.wVk.0, e.Anonymous.ki.dwFlags.0 & 2 != 0) })
            .collect();
        assert_eq!(keys, vec![(0x11, false), (0x10, false), (0x10, true), (0x11, true)], "down in order, up in reverse");
        assert!(Modifier::parse("ctrl+win").unwrap_err().to_string().contains("'win'"));
        assert_eq!(Modifier::parse("").unwrap(), vec![]);
    }

    #[test]
    fn tiny_moves_are_a_single_point() {
        assert_eq!(plan_path((5, 5), (6, 5), 1.0, 8.0), vec![PathPoint { x: 6, y: 5, t_ms: 0.0 }]);
    }
}
