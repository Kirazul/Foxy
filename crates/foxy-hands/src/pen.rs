//! Foxy's own pen: a synthetic pen device (Windows 10 1809 and later) that draws, taps and drags in a window
//! while the user keeps the real mouse. Pen input goes to the window under each point, whether or not it is in
//! front, so every point of a stroke must be over the target window (else [`Covered`], and the caller falls back
//! to borrowing the real mouse). An app that leaves pen input to Windows gets it as mouse input, which moves the
//! real cursor: the cursor is put back after each stroke.
//!
//! Measured in Paint (Windows 11, 100% scaling): pen strokes land within a pixel of where they were sent (about
//! half of 1-pixel rows collapse onto a neighbour, whatever the timing or HIMETRIC values), and pressure does not
//! change Paint's brush width. So the pen suits taps, drags and brush strokes; pixel-exact work (Paint's 1-pixel
//! pencil outlines for bucket fills) uses the real mouse.

use std::cell::RefCell;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Controls::{CreateSyntheticPointerDevice, HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAG_CONFIDENCE, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_NEW,
    POINTER_FLAG_NONE, POINTER_FLAG_PRIMARY, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO, POINTER_PEN_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, PEN_MASK_PRESSURE, PT_PEN, SetCursorPos, WindowFromPoint};

use crate::input::{FineTimer, check, cursor_pos, pause};

/// A point of a pen stroke was not over the target window (another window covers it, or it is off the window).
#[derive(Debug)]
pub struct Covered {
    pub at: (i32, i32),
    /// The top-level window there instead (0: none).
    pub by: isize,
}

impl fmt::Display for Covered {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "the point {},{} is not over the window being drawn in (covered or outside it)", self.at.0, self.at.1)
    }
}

impl std::error::Error for Covered {}

/// What a pen stroke did besides drawing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PenStroke {
    /// The app took the pen as mouse input, so the real cursor moved; it was put back.
    pub promoted: bool,
}

/// How fast and how hard the pen moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PenStyle {
    /// Pressure 0..=1024 while touching.
    pub pressure: u32,
    /// Milliseconds between pen frames, and the longest step in pixels between them (longer segments get frames
    /// in between).
    pub step_ms: u64,
    pub step_px: f64,
    /// Rest after touching down and before lifting, in milliseconds.
    pub settle_ms: u64,
}

impl Default for PenStyle {
    fn default() -> PenStyle {
        PenStyle { pressure: 512, step_ms: 3, step_px: 24.0, settle_ms: 8 }
    }
}

thread_local! {
    /// One pen device per thread, made on first use and kept (making one takes a few milliseconds).
    static DEVICE: RefCell<Option<HSYNTHETICPOINTERDEVICE>> = const { RefCell::new(None) };
}

fn device() -> Result<HSYNTHETICPOINTERDEVICE> {
    DEVICE.with(|d| {
        if let Some(h) = *d.borrow() {
            return Ok(h);
        }
        // SAFETY: creates a pen device owned by this thread; it lives until the thread ends.
        let h = unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_NONE) }?;
        *d.borrow_mut() = Some(h);
        Ok(h)
    })
}

/// Whether this Windows can inject pen input (makes the device if needed).
pub fn available() -> bool {
    device().is_ok()
}

/// The top-level window under a screen point.
pub fn top_window_at(x: i32, y: i32) -> isize {
    // SAFETY: plain queries with a point and a window handle.
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.0.is_null() {
            return 0;
        }
        GetAncestor(h, GA_ROOT).0 as isize
    }
}

fn frame(x: i32, y: i32, flags: POINTER_FLAGS, pressure: u32) -> POINTER_TYPE_INFO {
    let pen = POINTER_PEN_INFO {
        pointerInfo: POINTER_INFO { pointerType: PT_PEN, pointerId: 0, pointerFlags: flags, ptPixelLocation: POINT { x, y }, ..Default::default() },
        penMask: PEN_MASK_PRESSURE,
        pressure,
        ..Default::default()
    };
    POINTER_TYPE_INFO { r#type: PT_PEN, Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen } }
}

fn inject(dev: HSYNTHETICPOINTERDEVICE, x: i32, y: i32, flags: POINTER_FLAGS, pressure: u32) -> Result<()> {
    // SAFETY: one well-formed pen frame for a device this thread owns.
    unsafe { InjectSyntheticPointerInput(dev, &[frame(x, y, flags, pressure)]) }?;
    Ok(())
}

/// The points of a path with extra points on segments longer than `step` pixels.
fn densify(points: &[(i32, i32)], step: f64) -> Vec<(i32, i32)> {
    let mut out: Vec<(i32, i32)> = Vec::with_capacity(points.len());
    for &p in points {
        if let Some(&q) = out.last() {
            let (dx, dy) = ((p.0 - q.0) as f64, (p.1 - q.1) as f64);
            let n = ((dx.hypot(dy) / step.max(1.0)).ceil() as i32).max(1);
            for i in 1..n {
                let t = i as f64 / n as f64;
                out.push(((q.0 as f64 + dx * t).round() as i32, (q.1 as f64 + dy * t).round() as i32));
            }
        }
        if out.last() != Some(&p) {
            out.push(p);
        }
    }
    out
}

/// Draws a stroke through `points` (screen pixels) with the pen in `target` (a top-level window), or taps when
/// there is one point. Fails with [`Covered`] before touching anything when a point is not over `target`.
/// `trace` sees every point (and whether the pen touches), for Foxy's own pointer.
pub fn stroke(target: isize, points: &[(i32, i32)], style: PenStyle, cancel: &AtomicBool, trace: &mut dyn FnMut((i32, i32), bool)) -> Result<PenStroke> {
    let path = densify(points, style.step_px);
    let Some(&first) = path.first() else { return Ok(PenStroke::default()) };
    if let Some(&at) = path.iter().find(|p| top_window_at(p.0, p.1) != target) {
        return Err(Covered { at, by: top_window_at(at.0, at.1) }.into());
    }
    check(cancel)?;
    let dev = device()?;
    let cursor = cursor_pos();
    let _timer = FineTimer::new();
    let touch = POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_PRIMARY | POINTER_FLAG_CONFIDENCE;
    inject(dev, first.0, first.1, POINTER_FLAG_INRANGE | POINTER_FLAG_UPDATE | POINTER_FLAG_NEW, 0)?;
    trace(first, false);
    std::thread::sleep(Duration::from_millis(2));
    inject(dev, first.0, first.1, touch | POINTER_FLAG_DOWN, style.pressure)?;
    trace(first, true);
    let mut result = (|| -> Result<()> {
        pause(style.settle_ms, cancel)?;
        let start = Instant::now();
        for (i, &p) in path.iter().enumerate().skip(1) {
            let due = start + Duration::from_millis(style.step_ms * i as u64);
            let now = Instant::now();
            if due > now {
                pause((due - now).as_millis() as u64, cancel)?;
            }
            check(cancel)?;
            inject(dev, p.0, p.1, touch | POINTER_FLAG_UPDATE, style.pressure)?;
            trace(p, true);
        }
        if path.len() == 1 {
            // A dot: some apps paint only on a move.
            inject(dev, first.0 + 1, first.1, touch | POINTER_FLAG_UPDATE, style.pressure)?;
            std::thread::sleep(Duration::from_millis(style.step_ms.max(2)));
            inject(dev, first.0, first.1, touch | POINTER_FLAG_UPDATE, style.pressure)?;
        }
        pause(style.settle_ms, cancel)
    })();
    // Always lift the pen and take it out of range, even when cancelled.
    let last = *path.last().expect("not empty");
    let up = inject(dev, last.0, last.1, POINTER_FLAG_INRANGE | POINTER_FLAG_UP | POINTER_FLAG_PRIMARY, 0)
        .and_then(|_| inject(dev, last.0, last.1, POINTER_FLAG_UPDATE | POINTER_FLAG_NONE, 0));
    trace(last, false);
    if result.is_ok() {
        result = up;
    }
    // An app that let Windows turn the pen into a mouse (a browser that cancelled the pen to pan, say) moved the
    // real cursor onto the path: put it back (unless the user has moved it elsewhere since).
    let mut promoted = false;
    if let (Some(before), Some(now)) = (cursor, cursor_pos())
        && now != before
        && path.iter().any(|p| (now.0 - p.0).abs() <= 2 && (now.1 - p.1).abs() <= 2)
    {
        promoted = true;
        // SAFETY: plain call; the point is where the user's cursor was.
        let _ = unsafe { SetCursorPos(before.0, before.1) };
    }
    result.map(|_| PenStroke { promoted })
}

/// Taps (clicks with the pen) at a screen point in `target`.
pub fn tap(target: isize, x: i32, y: i32, cancel: &AtomicBool) -> Result<PenStroke> {
    let style = PenStyle { settle_ms: 25, ..PenStyle::default() };
    let r = stroke(target, &[(x, y), (x, y)], style, cancel, &mut |_, _| {});
    if let Err(e) = &r
        && e.downcast_ref::<Covered>().is_none()
    {
        bail!("the pen tap failed: {e:#}");
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_segments_get_frames_in_between() {
        let d = densify(&[(0, 0), (100, 0), (100, 10)], 24.0);
        assert_eq!(d.first(), Some(&(0, 0)));
        assert_eq!(d.last(), Some(&(100, 10)));
        assert!(d.contains(&(100, 0)));
        assert!(d.windows(2).all(|w| (w[1].0 - w[0].0).abs() <= 24 && (w[1].1 - w[0].1).abs() <= 24));
        assert_eq!(densify(&[(5, 5), (5, 5)], 24.0), vec![(5, 5)]);
    }
}
