//! Live Foxy Ink runs in Paint, through the agent's own draw tool (shared cursor): a house with a sun, a circle,
//! and a filled colour change. Saves a screenshot of the canvas after each run, then closes Paint without saving.
//!
//! cargo run -p foxy-brain --example paint_draw --release -- <folder for screenshots>
//! cargo run -p foxy-brain --example paint_draw --release -- close [shot.png]
//!     closes unsaved "Untitled" Paint windows without saving (after an agent run), with a screenshot first

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_brain::{Host, run_tool};
use foxy_core::{Pose, Rect};
use foxy_eyes::{Eyes, SnapshotOptions, list_windows};
use foxy_guard::Takeover;
use serde_json::json;

struct Console;

impl Host for Console {
    fn say(&self, _: &str) {}
    fn pose(&self, _: Pose) {}
    fn target(&self, _: Rect) {}
    fn approve(&self, action: &str, reason: &str) -> bool {
        println!("  (guard asked: {action}: {reason}; answered no)");
        false
    }
    fn ask(&self, _: &str) -> Option<String> {
        None
    }
    fn driving(&self, _: bool) {}
    fn debug(&self, text: &str) {
        if std::env::var("PD_DEBUG").is_ok() {
            println!("  debug: {text}");
        }
    }
}

const HOUSE: &str = "pen brush black 3
rect 250 450 400 350
polyline 200 470 450 230 700 470
rect 400 600 100 200
rect 290 520 80 70
rect 530 520 80 70
pen brush orange 3
circle 830 170 80
line 830 50 830 70
line 830 270 830 290
line 710 170 730 170
line 930 170 950 170";

const CIRCLE: &str = "pen pencil blue 2\ncircle 500 500 380";

const FILL: &str = "pen brush black 3
rect 150 200 300 300
circle 700 350 170
pen fill red
fill 300 350
pen fill green
fill 700 350";

fn paint_windows() -> Vec<isize> {
    list_windows().into_iter().filter(|w| w.process.eq_ignore_ascii_case("mspaint.exe")).map(|w| w.hwnd).collect()
}

/// Closes a Paint window without saving: WM_CLOSE, then "Don't save" in its dialog (through UI Automation).
fn close_without_saving(eyes: &mut Eyes, hwnd: isize) -> Result<()> {
    let host = Console;
    let takeover = Takeover::start();
    let _ = run_tool(eyes, &host, &takeover, hwnd, "press_keys", json!({ "keys": "esc" }));
    // SAFETY: posting WM_CLOSE to the Paint window this example opened.
    unsafe {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(HWND(hwnd as *mut _)), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, WPARAM(0), LPARAM(0))?;
    }
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(300));
        if !foxy_hands::is_window(hwnd) {
            return Ok(());
        }
        let Ok(scene) = eyes.snapshot_window(hwnd, &SnapshotOptions { max_elements: 200 }) else { continue };
        if let Some(b) = scene.elements.iter().find(|e| {
            let n = e.name.to_lowercase();
            e.role == "button" && (n == "ne pas enregistrer" || n == "don't save" || n == "don’t save")
        }) {
            eyes.invoke(b)?;
        }
    }
    if foxy_hands::is_window(hwnd) { bail!("Paint did not close") } else { Ok(()) }
}

fn main() -> Result<()> {
    // SAFETY: process-wide setting made once at start, as the app does.
    let _ = unsafe {
        windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    };
    let arg = std::env::args().nth(1).unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into());
    let mut eyes = Eyes::new()?;
    if arg == "close" {
        let shot = std::env::args().nth(2);
        for w in list_windows().into_iter().filter(|w| w.process.eq_ignore_ascii_case("mspaint.exe")) {
            if w.title.starts_with("Sans titre") || w.title.starts_with("Untitled") {
                if let Some(path) = &shot {
                    let _ = foxy_hands::focus_window(w.hwnd);
                    std::thread::sleep(Duration::from_millis(500));
                    if let Ok((png, _)) = foxy_eyes::screenshot_png(Some(foxy_hands::window_rect(w.hwnd)?), 1600) {
                        std::fs::write(path, png)?;
                        println!("screenshot: {path}");
                    }
                }
                println!("closing \"{}\": {:?}", w.title, close_without_saving(&mut eyes, w.hwnd).err());
            }
        }
        return Ok(());
    }
    let out = std::path::PathBuf::from(arg);
    std::fs::create_dir_all(&out)?;
    let host = Console;
    let takeover = Takeover::start();
    for (name, commands) in [("house-sun", HOUSE), ("circle", CIRCLE), ("fill-colours", FILL)] {
        let before = paint_windows();
        let _paint = std::process::Command::new("mspaint.exe").spawn()?;
        let until = Instant::now() + Duration::from_secs(15);
        let hwnd = loop {
            if let Some(&h) = paint_windows().iter().find(|h| !before.contains(h)) {
                break h;
            }
            if Instant::now() > until {
                return Err(anyhow!("Paint did not open"));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        std::thread::sleep(Duration::from_millis(1500));
        // Never draw into anything but the Paint window this example opened.
        if !foxy_hands::is_window(hwnd) || foxy_hands::window_process_id(hwnd) == 0 {
            bail!("the Paint window went away");
        }
        takeover.reset();
        let t = Instant::now();
        let result = run_tool(&mut eyes, &host, &takeover, hwnd, "draw", json!({ "commands": commands }));
        println!("{name}: {:.1} s: {}", t.elapsed().as_secs_f64(), match &result { Ok(r) => r.clone(), Err(e) => format!("ERROR {e:#}") });
        // The screenshot, with Paint in front for it.
        let _ = foxy_hands::focus_window(hwnd);
        std::thread::sleep(Duration::from_millis(400));
        let rect = foxy_hands::window_rect(hwnd)?;
        if let Ok((png, _)) = foxy_eyes::screenshot_png(Some(rect), 1600) {
            let path = out.join(format!("paint-{name}.png"));
            std::fs::write(&path, png)?;
            println!("  screenshot: {}", path.display());
        }
        close_without_saving(&mut eyes, hwnd)?;
        if takeover.taken_over() {
            println!("stopped: {}", takeover.reason());
            break;
        }
    }
    Ok(())
}
