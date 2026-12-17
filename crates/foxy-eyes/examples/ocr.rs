//! Prints the text OCR finds in the foreground window (after 2 s) or in a region `x y w h`.
//!
//! cargo run -p foxy-eyes --example ocr --release [-- x y w h]

use std::time::{Duration, Instant};

use foxy_core::Rect;
use foxy_eyes::ocr;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide setting made once at start, as the app does.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let nums: Vec<i32> = std::env::args().skip(1).filter_map(|s| s.parse().ok()).collect();
    let region = (nums.len() == 4).then(|| Rect::new(nums[0], nums[1], nums[2], nums[3]));
    if region.is_none() {
        println!("switch to the window to read; OCR in 2 s...");
        std::thread::sleep(Duration::from_secs(2));
    }
    let t = Instant::now();
    let lines = ocr(region)?;
    let took = t.elapsed();
    for l in &lines {
        println!("[{},{} {}x{}] {}", l.rect.x, l.rect.y, l.rect.w, l.rect.h, l.text);
    }
    println!("{} lines in {:.1} ms", lines.len(), took.as_secs_f64() * 1000.0);
    Ok(())
}
