//! Writes a screenshot (cursor drawn in) to the path given as the first argument, default `shot.png`.
//!
//! cargo run -p foxy-eyes --example shot --release [-- out.png [max_side]]

use std::time::Instant;

use foxy_eyes::screenshot_png;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide setting made once at start, as the app does.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let path = std::env::args().nth(1).unwrap_or_else(|| "shot.png".into());
    let max_side: u32 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(1600);
    let t = Instant::now();
    let (png, rect) = screenshot_png(None, max_side)?;
    let took = t.elapsed();
    std::fs::write(&path, &png)?;
    println!("captured {rect:?} -> {path} ({} KB) in {:.1} ms", png.len() / 1024, took.as_secs_f64() * 1000.0);
    Ok(())
}
