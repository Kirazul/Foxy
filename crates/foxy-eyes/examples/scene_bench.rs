//! Times read-only UI Automation snapshots of every visible window (no input is sent).
//!
//! `cargo run --release -p foxy-eyes --example scene_bench [part of a process name]`

use std::time::Instant;

use foxy_eyes::{Eyes, SnapshotOptions, list_windows};

fn main() -> anyhow::Result<()> {
    let mut eyes = Eyes::new()?;
    let opts = SnapshotOptions::default();
    let only = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    let t = Instant::now();
    let windows = list_windows();
    println!("list_windows: {} windows in {:.1} ms", windows.len(), t.elapsed().as_secs_f64() * 1e3);
    for w in windows.iter().filter(|w| !w.minimized && w.process.to_lowercase().contains(&only)).take(12) {
        let _ = eyes.snapshot_window(w.hwnd, &opts); // warm-up (Chromium wake-up, caches)
        let mut best = f64::MAX;
        let mut scene = None;
        for _ in 0..3 {
            let t = Instant::now();
            scene = eyes.snapshot_window(w.hwnd, &opts).ok();
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        let Some(s) = scene else { continue };
        println!(
            "{:>7.1} ms  {:>4} listed {:>5} omitted {:>5} above {:>5} below  {} | {}",
            best,
            s.elements.len(),
            s.omitted,
            s.above,
            s.below,
            s.process,
            foxy_core::clip(&s.window_title, 50)
        );
        for note in s.elements.iter().filter(|e| e.role == "note") {
            println!("           note: {}", foxy_core::clip(&note.name, 110));
        }
    }
    Ok(())
}
