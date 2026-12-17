//! Prints the scene of the foreground window (after 2 s), or of the first window whose title contains the
//! first argument, then times 10 snapshots.
//!
//! cargo run -p foxy-eyes --example snapshot --release [-- "title substring"]

use std::time::{Duration, Instant};

use foxy_eyes::{Eyes, SnapshotOptions, list_windows};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide setting made once at start, as the app does.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut eyes = Eyes::new()?;
    let opts = SnapshotOptions::default();
    let target = match std::env::args().nth(1) {
        Some(q) => {
            let q = q.to_lowercase();
            let w = list_windows()
                .into_iter()
                .find(|w| w.title.to_lowercase().contains(&q))
                .ok_or_else(|| anyhow::anyhow!("no window title contains {q:?}"))?;
            Some(w.hwnd)
        }
        None => {
            println!("switch to the window to read; snapshot in 2 s...");
            std::thread::sleep(Duration::from_secs(2));
            None
        }
    };
    let take = |eyes: &mut Eyes| match target {
        Some(h) => eyes.snapshot_window(h, &opts),
        None => eyes.snapshot(&opts),
    };

    let t = Instant::now();
    let scene = take(&mut eyes)?;
    let first = t.elapsed();
    println!("{}", scene.to_text());
    println!("revision {} | {} elements, {} omitted | first snapshot {:.1} ms", scene.revision, scene.elements.len(), scene.omitted, ms(first));

    let mut times = Vec::new();
    let mut stable = true;
    for _ in 0..10 {
        let t = Instant::now();
        let s = take(&mut eyes)?;
        times.push(t.elapsed());
        // Ids must survive re-reads: the same runtime id keeps its id.
        for e in &s.elements {
            if let Some(old) = scene.elements.iter().find(|o| !o.runtime_id.is_empty() && o.runtime_id == e.runtime_id) {
                stable &= old.id == e.id;
            }
        }
    }
    times.sort();
    let mut lw = Vec::new();
    for _ in 0..10 {
        let t = Instant::now();
        let n = list_windows().len();
        lw.push((t.elapsed(), n));
    }
    lw.sort();
    println!("list_windows x10: {} windows | min {:.2} ms | p50 {:.2} ms | max {:.2} ms", lw[0].1, ms(lw[0].0), ms(lw[4].0), ms(lw[9].0));
    println!(
        "10 runs: min {:.1} ms | p50 {:.1} ms | p90 {:.1} ms | max {:.1} ms | ids stable: {stable}",
        ms(times[0]),
        ms(times[4]),
        ms(times[8]),
        ms(times[9])
    );
    Ok(())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
