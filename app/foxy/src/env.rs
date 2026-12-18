//! `foxy env`: what Foxy knows about this PC and how it sees each open app; `--read-console <pid>`: the child
//! process that reads a console's text (attaching to a console would disturb the caller's own).

use std::time::{Duration, Instant};

use anyhow::Result;
use foxy_brain::environment;
use foxy_eyes::framework::tree_quality;
use foxy_eyes::{Eyes, SnapshotOptions, readiness};

/// `foxy env`: the PC profile, then one row per visible window: its technology, how Foxy handles it, how much
/// its UI Automation table holds, and whether it is ready for input.
pub fn run() -> Result<i32> {
    let t = Instant::now();
    let profile = environment::profile(Duration::from_secs(5)).ok_or_else(|| anyhow::anyhow!("awareness is off (FOXY_AWARE=0)"))?;
    println!("{}", environment::summary_line(&profile, &environment::search_engine()));
    println!("(read in {} ms; most used: {})\n", profile.millis.max(t.elapsed().as_millis() as u64), {
        let used: Vec<String> = profile.most_used.iter().map(|a| format!("{} {} min/{} runs", a.name, a.seconds / 60, a.runs)).collect();
        used.join(", ")
    });
    let mut eyes = Eyes::new()?;
    let opts = SnapshotOptions { max_elements: 400 };
    println!("{:<26} {:<34} {:<26} {:<9} {:<5} {:<8} {:>5} {:>6} {:>7}  ready", "app", "window class", "technology", "sees by", "keys", "wake", "named", "detect", "read");
    for w in foxy_eyes::list_windows().into_iter().filter(|w| !w.minimized) {
        let tech = eyes.app_tech(w.hwnd);
        let s = tech.strategy();
        let read = Instant::now();
        let scene = eyes.snapshot_window(w.hwnd, &opts).ok();
        let read_ms = read.elapsed().as_millis();
        let (quality, named, _) = scene.as_ref().map(tree_quality).unwrap_or((foxy_eyes::framework::Quality::Empty, 0, 0));
        let ready = readiness::check(w.hwnd, scene.as_ref());
        println!(
            "{:<26} {:<34} {:<26} {:<9} {:<5} {:<8} {:>5} {:>4}ms {:>5}ms  {}",
            clip(&w.process, 26),
            clip(&w.class, 34),
            clip(&tech.label(), 26),
            format!("{:?}", s.perception),
            if s.keyboard_first { "yes" } else { "" },
            format!("{:?}", s.wake),
            format!("{named}"),
            tech.millis,
            read_ms,
            ready.describe().unwrap_or_else(|| format!("yes ({quality:?} table)")),
        );
        if std::env::args().any(|a| a == "--why") {
            println!("    {}", tech.evidence.join("; "));
        }
    }
    Ok(0)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).chain(std::iter::once('…')).collect() }
}

/// `foxy --read-console <pid>`: prints the console's text as JSON (`{"error": …}` when it can't).
pub fn read_console(pid: &str) -> Result<i32> {
    let v = match pid.trim().parse::<u32>() {
        Ok(pid) => foxy_eyes::terminal::console_buffer(pid).unwrap_or_else(|e| serde_json::json!({ "error": format!("{e:#}") })),
        Err(_) => serde_json::json!({ "error": "--read-console needs a process id" }),
    };
    println!("{v}");
    Ok(0)
}
