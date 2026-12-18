//! Live drawing runs in Paint, each in a Paint window this example opens (and closes without saving), with a
//! screenshot of the canvas after each run:
//!
//! cargo run -p foxy-brain --example paint_draw --release -- <folder> scenes [name…]
//!     the test scenes painted through the agent's own draw tool (no model call)
//! cargo run -p foxy-brain --example paint_draw --release -- <folder> agent [name…]
//!     the test prompts through the whole agent with the model in FOXY_API_KEY / FOXY_MODEL (uses the API)
//! cargo run -p foxy-brain --example paint_draw --release -- <folder> ink
//!     Foxy Ink line drawings (a house with a sun, a circle, a filled colour change)
//! cargo run -p foxy-brain --example paint_draw --release -- close [shot.png]
//!     closes unsaved "Untitled" Paint windows without saving (after an agent run), with a screenshot first

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_brain::{Host, run_task, run_tool};
use foxy_core::{Pose, Rect};
use foxy_eyes::{Eyes, SnapshotOptions, list_windows};
use foxy_guard::Takeover;
use serde_json::json;

/// A host that prints nothing but keeps the painting results (for the table).
#[derive(Default)]
struct Console {
    painted: Mutex<Vec<String>>,
}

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
        if text.starts_with("paint result:")
            && let Ok(mut p) = self.painted.lock()
        {
            p.push(text.to_string());
        }
        if std::env::var("PD_DEBUG").is_ok() {
            println!("  debug: {}", foxy_core::clip(text, 300));
        }
    }
}

/// The test set: name, prompt for the agent, the scene the draw tool gets in the scene runs. A prompt starting
/// with "+" continues in the previous run's Paint window.
const TESTS: &[(&str, &str, &str)] = &[
    ("house-sunny", "draw a house with sunny weather in Paint", "sky day; ground grass; house; tree; sun; 2 clouds"),
    ("colourful", "+make it more colourful", "edit; vivid; tulip; sunflower"),
    ("cat-garden", "draw a cat in a garden in Paint", "sky day; ground garden; cat; tulip; rose; sunflower; tree; sun"),
    ("red-car-sunset", "draw a red car on a road at sunset in Paint", "sky sunset; ground road; car red; sun"),
    ("mountain-lake", "draw a mountain landscape with a lake in Paint", "sky day; ground lake; snow-capped mountain; mountain; 2 evergreen trees; cloud; sun"),
    ("birthday-cake", "draw a birthday cake in Paint", "birthday cake"),
    ("beach", "draw a beach with palm trees and a sailboat in Paint", "sky day; ground beach; 2 palm trees; sailboat; sun; cloud"),
    ("winter-night", "draw a snowy winter night with a house and a snowman in Paint", "sky night; ground snow; house; snowman; 2 evergreen trees; crescent moon"),
    ("farm", "draw a farm with a cow, a pig and a tractor in Paint", "sky day; ground field; cow; pig; chicken; tractor; sun; cloud"),
    ("space", "draw a rocket in space with a planet in Paint", "sky space; ground moon; rocket; astronaut; ringed planet; star"),
];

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

/// Starts a new Paint window and returns it (never one the user had open).
fn open_paint() -> Result<isize> {
    let before = paint_windows();
    // Paint must not inherit this process's output pipe, or a caller reading it waits for Paint too.
    let _paint = std::process::Command::new("mspaint.exe").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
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
    // Never draw into anything but the Paint window this example opened (another app may hold the focus a while).
    for _ in 0..10 {
        let _ = foxy_hands::focus_window(hwnd);
        std::thread::sleep(Duration::from_millis(300));
        if foxy_hands::foreground_top() == hwnd {
            return Ok(hwnd);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    let _ = close_without_saving(&mut Eyes::new()?, hwnd);
    bail!("the new Paint window is not in front (the user is busy?); try again later")
}

/// Closes a Paint window without saving: WM_CLOSE, then "Don't save" in its dialog (through UI Automation); kills
/// the process this example started when that fails.
fn close_without_saving(eyes: &mut Eyes, hwnd: isize) -> Result<()> {
    // SAFETY: posting WM_CLOSE to a Paint window this example opened.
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
    let pid = foxy_hands::window_process_id(hwnd);
    if pid != 0 {
        let _ = std::process::Command::new("taskkill").args(["/PID", &pid.to_string(), "/F"]).output();
    }
    if foxy_hands::is_window(hwnd) { bail!("Paint did not close") } else { Ok(()) }
}

fn screenshot(hwnd: isize, path: &std::path::Path) {
    let _ = foxy_hands::focus_window(hwnd);
    std::thread::sleep(Duration::from_millis(400));
    if let Ok(rect) = foxy_hands::window_rect(hwnd)
        && let Ok((png, _)) = foxy_eyes::screenshot_png(Some(rect), 1600)
        && std::fs::write(path, png).is_ok()
    {
        println!("  screenshot: {}", path.display());
    }
}

fn main() -> Result<()> {
    // SAFETY: process-wide setting made once at start, as the app does.
    let _ = unsafe {
        windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = args.first().cloned().unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into());
    let mut eyes = Eyes::new()?;
    if arg == "close" {
        for w in list_windows().into_iter().filter(|w| w.process.eq_ignore_ascii_case("mspaint.exe")) {
            if w.title.starts_with("Sans titre") || w.title.starts_with("Untitled") {
                if let Some(path) = args.get(1) {
                    screenshot(w.hwnd, std::path::Path::new(path));
                }
                println!("closing \"{}\": {:?}", w.title, close_without_saving(&mut eyes, w.hwnd).err());
            }
        }
        return Ok(());
    }
    let out = std::path::PathBuf::from(arg);
    std::fs::create_dir_all(&out)?;
    let what = args.get(1).map(String::as_str).unwrap_or("scenes");
    let only: Vec<&str> = args.iter().skip(2).map(String::as_str).collect();
    let host = Console::default();
    let takeover = Takeover::start();
    match what {
        "ink" => {
            for (name, commands) in [("house-sun", HOUSE), ("circle", CIRCLE), ("fill-colours", FILL)] {
                let hwnd = open_paint()?;
                takeover.reset();
                let t = Instant::now();
                let result = run_tool(&mut eyes, &host, &takeover, hwnd, "draw", json!({ "commands": commands }));
                println!("{name}: {:.1} s: {}", t.elapsed().as_secs_f64(), match &result { Ok(r) => r.clone(), Err(e) => format!("ERROR {e:#}") });
                screenshot(hwnd, &out.join(format!("paint-{name}.png")));
                close_without_saving(&mut eyes, hwnd)?;
            }
        }
        "web" => {
            // Foxy Ink in a web canvas: an isolated Edge app window (its own profile in the output folder) on a
            // local page whose canvas draws pointer events and counts them by kind.
            let page = args.get(2).ok_or_else(|| anyhow!("web needs the page path"))?;
            let profile = out.join("edge-profile");
            let before: Vec<isize> = list_windows().into_iter().map(|w| w.hwnd).collect();
            let mut edge = std::process::Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
                .arg(format!("--user-data-dir={}", profile.display()))
                .args(["--no-first-run", "--no-default-browser-check", "--window-size=1000,720", "--window-position=200,120"])
                .arg(format!("--app=file:///{}", page.replace('\\', "/")))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()?;
            let until = Instant::now() + Duration::from_secs(20);
            let hwnd = loop {
                if let Some(w) = list_windows().into_iter().find(|w| !before.contains(&w.hwnd) && w.title.contains("Foxy canvas test")) {
                    break w.hwnd;
                }
                if Instant::now() > until {
                    let _ = edge.kill();
                    bail!("the test page did not open");
                }
                std::thread::sleep(Duration::from_millis(250));
            };
            std::thread::sleep(Duration::from_millis(1200));
            let _ = foxy_hands::focus_window(hwnd);
            std::thread::sleep(Duration::from_millis(300));
            let result = if foxy_hands::foreground_top() == hwnd {
                takeover.reset();
                let mut cursor = Default::default();
                // SAFETY: plain query of the cursor position.
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor) };
                let t = Instant::now();
                let r = run_tool(&mut eyes, &host, &takeover, hwnd, "draw", json!({ "commands": HOUSE }));
                let mut after = Default::default();
                // SAFETY: as above.
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut after) };
                format!("{:.1} s: {}; cursor before {:?} after {:?}", t.elapsed().as_secs_f64(), match &r { Ok(r) => r.clone(), Err(e) => format!("ERROR {e:#}") }, (cursor.x, cursor.y), (after.x, after.y))
            } else {
                "the test page is not in front; skipped".into()
            };
            println!("web: {result}");
            screenshot(hwnd, &out.join("web-house.png"));
            // SAFETY: closing the window this example opened.
            unsafe {
                use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(HWND(hwnd as _)), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            std::thread::sleep(Duration::from_secs(2));
            let _ = edge.kill();
        }
        "drag" => {
            // A plain drag with the pencil across the canvas: Foxy's pen first, the user's mouse left alone.
            let hwnd = open_paint()?;
            takeover.reset();
            let _ = run_tool(&mut eyes, &host, &takeover, hwnd, "draw", json!({ "commands": "tool pencil" }));
            let r = foxy_hands::window_rect(hwnd)?;
            let (y, x0, x1) = (r.y + r.h / 2, r.x + r.w / 3, r.x + 2 * r.w / 3);
            let mut cursor = Default::default();
            // SAFETY: plain query of the cursor position.
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor) };
            let t = Instant::now();
            let result = run_tool(&mut eyes, &host, &takeover, hwnd, "drag", json!({ "from": [x0, y], "to": [x1, y + 60], "coords": "screen" }));
            let mut after = Default::default();
            // SAFETY: as above.
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut after) };
            println!("drag: {:.1} s: {}; cursor before {:?} after {:?}", t.elapsed().as_secs_f64(), match &result { Ok(r) => r.clone(), Err(e) => format!("ERROR {e:#}") }, (cursor.x, cursor.y), (after.x, after.y));
            screenshot(hwnd, &out.join("paint-drag.png"));
            close_without_saving(&mut eyes, hwnd)?;
        }
        "scenes" | "agent" => {
            let client = if what == "agent" {
                let cfg = foxy_core::ModelConfig::from_env().ok_or_else(|| anyhow!("set FOXY_API_KEY (and FOXY_MODEL) for agent runs"))?;
                println!("model: {}", cfg.model);
                Some(foxy_brain::Client::new(cfg))
            } else {
                None
            };
            let mut open: Option<isize> = None;
            let mut rows = Vec::new();
            for (name, prompt, scene) in TESTS {
                let follow = prompt.starts_with('+');
                if !only.is_empty() && !only.contains(name) {
                    continue;
                }
                if !follow && let Some(h) = open.take() {
                    close_without_saving(&mut eyes, h)?;
                }
                takeover.reset();
                if let Ok(mut p) = host.painted.lock() {
                    p.clear();
                }
                let t = Instant::now();
                let (line, hwnd) = match &client {
                    None => {
                        let hwnd = match open {
                            Some(h) if follow => h,
                            _ => open_paint()?,
                        };
                        let r = run_tool(&mut eyes, &host, &takeover, hwnd, "draw", json!({ "scene": scene }));
                        (match r { Ok(r) => r, Err(e) => format!("ERROR {e:#}") }, Some(hwnd))
                    }
                    Some(client) => {
                        // The agent opens Paint itself (or works in the one from the previous prompt).
                        let before = paint_windows();
                        if let Some(h) = open {
                            let _ = foxy_hands::focus_window(h);
                            std::thread::sleep(Duration::from_millis(300));
                        }
                        let o = run_task(prompt.trim_start_matches('+'), client, &mut eyes, &host, &takeover);
                        let new = paint_windows().into_iter().find(|h| !before.contains(h));
                        (format!("{} steps, {} tokens: {}", o.steps, o.tokens, foxy_core::clip(&o.summary, 200)), new.or(open))
                    }
                };
                let secs = t.elapsed().as_secs_f64();
                let painted = host.painted.lock().map(|p| p.join(" | ")).unwrap_or_default();
                println!("{name}: {secs:.1} s: {line}\n  {painted}");
                rows.push(format!("{name:16} {secs:5.1} s  {}", painted.trim_start_matches("paint result: ")));
                if let Some(h) = hwnd {
                    screenshot(h, &out.join(format!("{what}-{name}.png")));
                    open = Some(h);
                }
                if takeover.taken_over() {
                    println!("stopped: {}", takeover.reason());
                    break;
                }
            }
            if let Some(h) = open {
                close_without_saving(&mut eyes, h)?;
            }
            println!("\n{}", rows.join("\n"));
        }
        other => bail!("unknown run \"{other}\": scenes, agent, ink or close"),
    }
    Ok(())
}
