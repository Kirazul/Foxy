//! Drives a Notepad window it opens itself: types Unicode text, presses combos, moves, clicks, drags and
//! scrolls, reads the result back through foxy-eyes, then clears the text, saves the (empty) file, closes the
//! tab and deletes the file.
//!
//! Safety: every keystroke goes through `type_text_into` / `press_keys_into` bound to the Notepad window this
//! demo opened, and every mouse action first checks that this window is in front and under the target point.
//! The takeover watcher is armed: touching the mouse or keyboard stops the demo at once.
//!
//! cargo run -p foxy-hands --example notepad_demo --release

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use foxy_eyes::{Eyes, SnapshotOptions, WindowInfo, list_windows};
use foxy_guard::Takeover;
use foxy_hands::{Button, click, drag, focus_window, launch, move_to, press_keys_into, scroll, type_text_into};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, PostMessageW, WM_CLOSE, WindowFromPoint,
};

const MARK: &str = "foxy-demo";

fn main() -> Result<()> {
    // SAFETY: process-wide setting made once at start, as the app does.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let takeover = Takeover::start();
    takeover.reset();
    let cancel = takeover.token();
    let file = std::env::temp_dir().join(format!("{MARK}-{}.txt", std::process::id()));
    std::fs::write(&file, "")?;
    let start_cursor = cursor();
    let before = notepad_windows();

    let mut ours: Option<isize> = None;
    let result = run(&file, &takeover, &cancel, &before, &mut ours);
    takeover.arm(false);
    let taken_over = cancel.load(Ordering::SeqCst);

    // Clean up our window only. Keys only if it is in front and the user did not take over.
    if let Some(h) = ours {
        let never = AtomicBool::new(false);
        if !taken_over && root(foreground()) == h {
            let _ = press_keys_into(h, "ctrl+a delete ctrl+s", &never);
            std::thread::sleep(Duration::from_millis(400));
            let _ = press_keys_into(h, "ctrl+w", &never);
            std::thread::sleep(Duration::from_millis(600));
        }
    }
    // Close any Notepad window the demo created (Win11 Notepad may restore older tabs into it; its session
    // keeps them). Windows that were open before are never touched.
    for h in notepad_windows().into_iter().filter(|h| !before.contains(h)) {
        // SAFETY: posting WM_CLOSE to a window handle; stale handles are ignored by Windows.
        let _ = unsafe { PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    std::thread::sleep(Duration::from_millis(800));
    let leftover = notepad_windows().into_iter().any(|h| !before.contains(&h));
    let _ = std::fs::remove_file(&file);
    if !taken_over {
        let _ = move_to(start_cursor.0, start_cursor.1, &AtomicBool::new(false));
    }
    println!("cleanup: user took over: {taken_over}, new notepad window left open: {leftover}, file removed: {}", !file.exists());
    result
}

fn run(
    file: &std::path::Path,
    takeover: &Takeover,
    cancel: &AtomicBool,
    before: &[isize],
    ours: &mut Option<isize>,
) -> Result<()> {
    let t = Instant::now();
    let what = launch(&format!("notepad \"{}\"", file.display()))?;
    println!("launch: {what} ({} ms)", t.elapsed().as_millis());

    // Our window = a new Notepad window whose title names our file.
    let deadline = Instant::now() + Duration::from_secs(8);
    let win: WindowInfo = loop {
        let found = list_windows()
            .into_iter()
            .find(|w| w.process.eq_ignore_ascii_case("notepad.exe") && !before.contains(&w.hwnd) && w.title.contains(MARK));
        if let Some(w) = found {
            break w;
        }
        if Instant::now() > deadline {
            bail!("no new Notepad window for our file appeared (Notepad may have opened it in an existing window; not touching that)");
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let h = win.hwnd;
    *ours = Some(h);
    focus_window(h)?;
    std::thread::sleep(Duration::from_millis(500));
    focus_window(h)?;
    println!("focused our window {h:#x}: \"{}\"", win.title);
    takeover.arm(true);

    let r = list_windows().into_iter().find(|w| w.hwnd == h).context("our window vanished")?.rect;
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);

    // Mouse: two moves inside our window, measuring landing accuracy, then a click in the text area.
    for (x, y) in [(r.x + 60, r.y + r.h - 80), (cx, cy)] {
        ensure_ours_at(h, x, y)?;
        let t = Instant::now();
        move_to(x, y, cancel)?;
        println!("move_to({x},{y}) took {} ms, landed at {:?}", t.elapsed().as_millis(), cursor());
    }
    ensure_ours_at(h, cx, cy)?;
    click(cx, cy, Button::Left, 1, cancel)?;

    // Typing: layout keys, Unicode packets, a surrogate pair, Enter and Tab — only into our window.
    let line = "Hello from Foxy ✓ café 🦊\nsecond line\tafter a tab\n";
    let t = Instant::now();
    type_text_into(h, line, cancel)?;
    println!("typed {} chars in {} ms", line.chars().count(), t.elapsed().as_millis());

    // Long text goes through the clipboard (saved and restored; Ctrl+V only while our window is in front).
    let long = format!("{}\n", "Foxy pastes long text. ".repeat(20));
    let t = Instant::now();
    type_text_into(h, &long, cancel)?;
    println!("pasted {} chars in {} ms", long.chars().count(), t.elapsed().as_millis());

    // Keys, a double-click, a drag-select and scrolling — all inside the text area.
    press_keys_into(h, "ctrl+home shift+ctrl+right ctrl+end", cancel)?;
    let (tx, ty) = (r.x + 120, r.y + r.h / 3);
    ensure_ours_at(h, tx, ty)?;
    click(tx, ty, Button::Left, 2, cancel)?;
    let (from, to) = ((r.x + 40, r.y + r.h / 3), (r.x + r.w / 2, r.y + r.h / 3 + 40));
    ensure_ours_at(h, from.0, from.1)?;
    ensure_ours_at(h, to.0, to.1)?;
    drag(from, to, cancel)?;
    ensure_ours_at(h, cx, cy)?;
    scroll(cx, cy, 3, cancel)?;
    ensure_ours_at(h, cx, cy)?;
    scroll(cx, cy, -3, cancel)?;
    press_keys_into(h, "ctrl+end", cancel)?;
    takeover.arm(false);

    // Read it back with the eyes.
    std::thread::sleep(Duration::from_millis(300));
    let mut eyes = Eyes::new()?;
    let scene = eyes.snapshot_window(h, &SnapshotOptions::default())?;
    let doc = scene.elements.iter().find(|e| e.role == "document" || e.role == "edit");
    let Some(v) = doc.and_then(|e| e.value.clone()) else {
        bail!("could not read the document back:\n{}", scene.to_text());
    };
    let ok = v.starts_with("Hello from Foxy ✓ café 🦊\rsecond line\tafter a tab\rFoxy pastes long text. ");
    println!("read back ({} chars): {:?}… -> {}", v.chars().count(), v.chars().take(60).collect::<String>(), if ok { "OK" } else { "MISMATCH" });
    if !ok {
        bail!("the text read back does not match what was typed");
    }
    Ok(())
}

fn notepad_windows() -> Vec<isize> {
    list_windows().into_iter().filter(|w| w.process.eq_ignore_ascii_case("notepad.exe")).map(|w| w.hwnd).collect()
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: p is a valid out pointer.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn foreground() -> HWND {
    // SAFETY: no preconditions.
    unsafe { GetForegroundWindow() }
}

fn root(h: HWND) -> isize {
    // SAFETY: GetAncestor accepts any handle value.
    unsafe { GetAncestor(h, GA_ROOT) }.0 as isize
}

/// Never click anything but our own Notepad: it must be in front and be the window under the point.
fn ensure_ours_at(h: isize, x: i32, y: i32) -> Result<()> {
    if root(foreground()) != h {
        bail!("stopped: our Notepad window is no longer in front");
    }
    // SAFETY: plain hit test.
    let under = root(unsafe { WindowFromPoint(POINT { x, y }) });
    if under != h {
        bail!("stopped: something else is on top of our Notepad window at ({x},{y})");
    }
    Ok(())
}
