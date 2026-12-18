//! Measures Foxy Ink and drags on a test canvas this example opens itself: a plain Win32 window that records every
//! mouse event it receives into its own bitmap (3 px black lines while the left button is down).
//!
//! 1. Draws a house with a sun (Foxy Ink, fitted into the canvas) and compares the canvas's own record with the
//!    intended strokes (recall / precision / IoU), plus the same check from a screen capture as the agent does.
//! 2. Drags A to B at each speed: endpoint error, number of intermediate WM_MOUSEMOVE, time.
//! 3. A drag cancelled midway must be released back at its start point.
//!
//! Safety: the real mouse moves for a few seconds. Before every test the foreground window must be this canvas
//! (else the run aborts), and the takeover watcher is armed: touching the mouse or keyboard stops it at once.
//! The canvas closes itself at the end and the pointer is put back.
//!
//! cargo run -p foxy-hands --example ink_canvas --release [-- <folder for the PNGs>]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use foxy_guard::Takeover;
use foxy_hands::ink::{self, Drawing, Fit, Op, Pt, Speed};
use foxy_hands::stroke::{self, DragStyle};
use foxy_hands::{Button, focus_window, move_to};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, ClientToScreen, DIB_RGB_COLORS, EndPaint, InvalidateRect, PAINTSTRUCT,
    SRCCOPY, StretchDIBits,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SW_SHOW, ShowWindow,
    TranslateMessage, WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WNDCLASSW, WS_CAPTION,
    WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

const W: i32 = 900;
const H: i32 = 600;
const PEN: i32 = 3;

/// What the canvas received.
#[derive(Default)]
struct Record {
    px: Vec<u8>,
    down: bool,
    last: (i32, i32),
    moves_down: usize,
    downs: Vec<(i32, i32)>,
    ups: Vec<(i32, i32)>,
}

static REC: Mutex<Option<Record>> = Mutex::new(None);
static HWND_OF: AtomicIsize = AtomicIsize::new(0);

fn with<R>(f: impl FnOnce(&mut Record) -> R) -> R {
    let mut g = REC.lock().unwrap();
    f(g.get_or_insert_with(|| Record { px: vec![255; (W * H * 4) as usize], ..Default::default() }))
}

fn dot(r: &mut Record, x: i32, y: i32) {
    for dy in -(PEN / 2)..=(PEN / 2) {
        for dx in -(PEN / 2)..=(PEN / 2) {
            let (px, py) = (x + dx, y + dy);
            if (0..W).contains(&px) && (0..H).contains(&py) {
                let i = ((py * W + px) * 4) as usize;
                r.px[i..i + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
    }
}

fn line(r: &mut Record, a: (i32, i32), b: (i32, i32)) {
    let n = (b.0 - a.0).abs().max((b.1 - a.1).abs()).max(1);
    for i in 0..=n {
        let t = i as f64 / n as f64;
        dot(r, (a.0 as f64 + (b.0 - a.0) as f64 * t).round() as i32, (a.1 as f64 + (b.1 - a.1) as f64 * t).round() as i32);
    }
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            let p = xy(lp);
            // SAFETY: our own window.
            unsafe { SetCapture(h) };
            with(|r| {
                r.down = true;
                r.last = p;
                r.downs.push(p);
                dot(r, p.0, p.1);
            });
            // SAFETY: our own window.
            let _ = unsafe { InvalidateRect(Some(h), None, false) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = xy(lp);
            let drew = with(|r| {
                if r.down {
                    let last = r.last;
                    line(r, last, p);
                    r.last = p;
                    r.moves_down += 1;
                }
                r.down
            });
            if drew {
                // SAFETY: our own window.
                let _ = unsafe { InvalidateRect(Some(h), None, false) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let p = xy(lp);
            with(|r| {
                if r.down {
                    let last = r.last;
                    line(r, last, p);
                }
                r.down = false;
                r.ups.push(p);
            });
            // SAFETY: our own capture.
            let _ = unsafe { ReleaseCapture() };
            // SAFETY: our own window.
            let _ = unsafe { InvalidateRect(Some(h), None, false) };
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: standard paint of our own window from our own buffer.
            unsafe {
                let dc = BeginPaint(h, &mut ps);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: W,
                        biHeight: -H,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let px = with(|r| r.px.clone());
                StretchDIBits(dc, 0, 0, W, H, 0, 0, W, H, Some(px.as_ptr().cast()), &bmi, DIB_RGB_COLORS, SRCCOPY);
                let _ = EndPaint(h, &ps);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends our message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for our own window.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn reset() {
    with(|r| *r = Record { px: vec![255; (W * H * 4) as usize], ..Default::default() });
}

/// The canvas's client area on screen.
fn client() -> (i32, i32) {
    let h = HWND(HWND_OF.load(Ordering::SeqCst) as *mut _);
    let mut p = POINT::default();
    // SAFETY: our own window; p is a valid out pointer.
    let _ = unsafe { ClientToScreen(h, &mut p) };
    (p.x, p.y)
}

/// Brings the canvas to the front for the next test, then checks it is there.
fn front() -> Result<()> {
    let _ = focus_window(HWND_OF.load(Ordering::SeqCst));
    std::thread::sleep(Duration::from_millis(120));
    ensure_ours()
}

/// Aborts unless the canvas is the foreground window (never draw into anything else).
fn ensure_ours() -> Result<()> {
    // SAFETY: plain queries.
    let (fg, mut pid) = (unsafe { GetForegroundWindow() }, 0u32);
    // SAFETY: pid is a valid out pointer.
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    if pid != std::process::id() || fg.0 as isize != HWND_OF.load(Ordering::SeqCst) {
        bail!("the canvas is not in front (pid {pid}); aborting without touching anything else");
    }
    Ok(())
}

fn mask_of_record() -> ink::Mask {
    with(|r| {
        let mut m = ink::Mask::new(W as usize, H as usize);
        for i in 0..(W * H) as usize {
            m.bits[i] = r.px[i * 4] < 128;
        }
        m
    })
}

fn save_png(path: &std::path::Path) {
    let px = with(|r| r.px.clone());
    if let Some(mut pm) = resvg::tiny_skia::Pixmap::new(W as u32, H as u32) {
        for (i, c) in pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            c.copy_from_slice(&[px[i * 4 + 2], px[i * 4 + 1], px[i * 4], 255]);
        }
        let _ = pm.save_png(path);
    }
}

const HOUSE: &str = "
view 1000 700
rect 250 330 400 330
polyline 200 350 450 110 700 350
rect 400 480 100 180
rect 290 400 80 70
rect 530 400 80 70
circle 840 140 80
line 840 20 840 40
line 840 240 840 260
line 720 140 740 140
line 940 140 960 140
M 60 640 C 200 560 350 700 500 640 S 800 580 950 640
A 30 30 0 0 1 950 600
";

fn tests(cancel: &AtomicBool, out: &std::path::Path) -> Result<()> {
    let (cx, cy) = client();
    let canvas = (cx as f64, cy as f64, W as f64, H as f64);
    println!("canvas at {cx},{cy} {W}x{H}");

    // 1. Drawing.
    for speed_name in ["fast", "normal"] {
        reset();
        front()?;
        let d = Drawing::parse(HOUSE)?;
        let fit = Fit::new(d.view, canvas, 24.0);
        let ops = d.plan(fit, 0.6, 400.0, (cx as f64, cy as f64))?;
        let strokes: Vec<Vec<Pt>> = ops.iter().filter_map(|o| if let Op::Stroke(s) = o { Some(s.clone()) } else { None }).collect();
        let speed = Speed::named(speed_name);
        let before = foxy_eyes::capture_pixels(foxy_core::Rect::new(cx, cy, W, H))?.0;
        let t = Instant::now();
        for s in &strokes {
            ensure_ours()?;
            stroke::stroke(s, Button::Left, &[], speed, cancel, &mut |_, _| {})?;
        }
        let took = t.elapsed();
        std::thread::sleep(Duration::from_millis(150));
        let after = foxy_eyes::capture_pixels(foxy_core::Rect::new(cx, cy, W, H))?.0;
        let intended = ink::rasterize(&strokes, (cx as f64, cy as f64), W as usize, H as usize, PEN as f64);
        let exact = ink::score(&intended, &mask_of_record(), 0);
        let tol1 = ink::score(&intended, &mask_of_record(), 1);
        let _ = exact;
        let screen = ink::score(&intended, &ink::changed(&before, &after, W as usize, H as usize, 40), 4);
        let points: usize = strokes.iter().map(|s| s.len()).sum();
        println!(
            "draw [{speed_name}]: {} strokes, {points} points, {:.2} s (estimate {:.2} s), travel {:.0} px | canvas record (1 px tolerance): recall {:.3} precision {:.3} IoU {:.3} (exact pixels IoU {:.3}) | screen check: recall {:.3} precision {:.3} IoU {:.3} -> {}",
            strokes.len(),
            took.as_secs_f64(),
            speed.estimate_ms(&strokes) as f64 / 1000.0,
            ink::travel(&strokes, (cx as f64, cy as f64)),
            tol1.recall,
            tol1.precision,
            tol1.iou,
            exact.iou,
            screen.recall,
            screen.precision,
            screen.iou,
            if screen.verified() { "verified" } else { "UNVERIFIED" }
        );
        save_png(&out.join(format!("ink-canvas-house-{speed_name}.png")));
    }

    // 2. Drags.
    for speed_name in ["fast", "normal", "slow"] {
        reset();
        front()?;
        let a = (cx + 120, cy + 450);
        let b = (cx + 760, cy + 130);
        let t = Instant::now();
        stroke::drag_path(&[a, b], Button::Left, &[], DragStyle::named(speed_name, 0), cancel, &mut |_, _| {})?;
        let took = t.elapsed();
        std::thread::sleep(Duration::from_millis(60));
        let (down, up, moves) = with(|r| (r.downs.first().copied(), r.ups.last().copied(), r.moves_down));
        let err = |p: Option<(i32, i32)>, q: (i32, i32)| p.map_or(f64::NAN, |p| ((p.0 + cx - q.0) as f64).hypot((p.1 + cy - q.1) as f64));
        println!(
            "drag [{speed_name}]: {} ms, {moves} moves while held, press error {:.1} px, release error {:.1} px",
            took.as_millis(),
            err(down, a),
            err(up, b)
        );
    }

    // 3. A drag stopped midway goes back to its start before the release.
    reset();
    front()?;
    let a = (cx + 150, cy + 300);
    let b = (cx + 750, cy + 300);
    let stop = AtomicBool::new(false);
    let t = Instant::now();
    let r = stroke::drag_path(&[a, b], Button::Left, &[], DragStyle::named("slow", 0), &stop, &mut |p, _| {
        if p.0 > a.0 + 250 {
            stop.store(true, Ordering::SeqCst);
        }
        let _ = cancel;
    });
    std::thread::sleep(Duration::from_millis(60));
    let (up, moves) = with(|r| (r.ups.last().copied(), r.moves_down));
    let back = up.map_or(f64::NAN, |p| ((p.0 + cx - a.0) as f64).hypot((p.1 + cy - a.1) as f64));
    println!(
        "cancelled drag: {} after {} ms, {moves} moves, released {:.1} px from the start point ({})",
        if r.is_err() { "stopped" } else { "NOT stopped" },
        t.elapsed().as_millis(),
        back,
        if back <= 2.0 { "carried back" } else { "NOT carried back" }
    );
    Ok(())
}

fn main() -> Result<()> {
    // SAFETY: process-wide setting made once at start.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into()));
    let _ = std::fs::create_dir_all(&out);
    let takeover = Takeover::start();
    takeover.reset();
    let cancel = takeover.token();
    let mut start = POINT::default();
    // SAFETY: valid out pointer.
    let _ = unsafe { GetCursorPos(&mut start) };

    // SAFETY: registering and creating our own window with a proc that lives for the program.
    let hwnd = unsafe {
        let cls = WNDCLASSW { lpfnWndProc: Some(proc_), lpszClassName: w!("FoxyInkCanvas"), ..Default::default() };
        RegisterClassW(&cls);
        let mut r = RECT { left: 0, top: 0, right: W, bottom: H };
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE;
        let _ = windows::Win32::UI::WindowsAndMessaging::AdjustWindowRect(&mut r, style, false);
        CreateWindowExW(
            Default::default(),
            w!("FoxyInkCanvas"),
            w!("Foxy Ink test canvas"),
            style,
            200,
            150,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            None,
            None,
        )?
    };
    HWND_OF.store(hwnd.0 as isize, Ordering::SeqCst);
    // SAFETY: our own window.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
    let pump = || {
        let mut msg = MSG::default();
        // SAFETY: standard pump on the thread that owns the window.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    };
    for _ in 0..20 {
        pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut rc = RECT::default();
    // SAFETY: our own window.
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    focus_window(hwnd.0 as isize)?;
    takeover.arm(true);
    // The tests run on a worker while this thread pumps the canvas's messages.
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let worker = {
        let (cancel, done, out) = (cancel.clone(), done.clone(), out.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            let r = tests(&cancel, &out);
            done.store(true, Ordering::SeqCst);
            r
        })
    };
    while !done.load(Ordering::SeqCst) {
        pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    takeover.arm(false);
    let result = worker.join().expect("worker");
    // SAFETY: closing our own window.
    let _ = unsafe { DestroyWindow(hwnd) };
    pump();
    let _ = move_to(start.x, start.y, &AtomicBool::new(false));
    if cancel.load(Ordering::SeqCst) {
        println!("stopped: {}", takeover.reason());
    }
    result
}
