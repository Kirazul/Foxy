//! Measures Foxy's animations: CPU time, frame pacing and draw time. It never moves the mouse or presses keys;
//! Foxy just peeks in at the right edge a few times. Run a release build, so the numbers mean something:
//!
//! ```text
//! cargo run --release -p foxy-face --example anim_bench            # the real face: edge peek, bubble, exit
//! set FOXY_COMPOSITION=0 and run it again                           # the same with the GDI fallback
//! cargo run --release -p foxy-face --example anim_bench -- dcomp   # a DirectComposition prototype of the peek
//! cargo run --release -p foxy-face --example anim_bench -- dcomp warp   # the same on the software rasterizer
//! cargo run --release -p foxy-face --example anim_bench -- edges   # every edge, glides and pose changes
//! cargo run --release -p foxy-face --example anim_bench -- clock   # how evenly each frame clock ticks
//! cargo run --release -p foxy-face --example anim_bench -- chat    # chat and quick bar: open latency, status
//!     latency, 1,000 messages (memory, scroll), resizing, GDI/USER handles over 100 open/close cycles
//! ```

use std::time::{Duration, Instant};

use foxy_core::Rect;
use foxy_face::{Face, FaceCmd, perf};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
use windows::Win32::System::WindowsProgramming::{QueryProcessCycleTime, QueryThreadCycleTime};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetSystemMetrics, KillTimer, MSG, PM_REMOVE, PeekMessageW, SM_CXSCREEN, SM_CYSCREEN, SetTimer,
    TranslateMessage, WM_TIMER,
};

const TEXT: &str = "Opening Notepad and typing your note, then I'll save it to the desktop as notes.txt.";

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide setting before any window exists.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let ghz = cycles_per_ns();
    println!("display refresh {:.1} Hz, cpu clock {ghz:.2} GHz", refresh_hz());
    match std::env::args().nth(1).as_deref() {
        Some("dcomp") => dcomp::run(ghz),
        Some("clock") => clocks(),
        Some("edges") => edges(ghz),
        Some("chat") => chat(ghz),
        _ => gdi(ghz),
    }
}

/// CPU cycles used by the whole process so far.
fn cycles() -> u64 {
    let mut c = 0;
    // SAFETY: c is a valid out-pointer; the pseudo-handle needs no closing.
    let _ = unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut c) };
    c
}

/// Cycles per nanosecond, from a 100 ms busy loop on this thread.
fn cycles_per_ns() -> f64 {
    let thread = |c: &mut u64| {
        // SAFETY: valid out-pointer; pseudo-handle.
        let _ = unsafe { QueryThreadCycleTime(GetCurrentThread(), c) };
    };
    let (mut a, mut b) = (0, 0);
    thread(&mut a);
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(100) {
        std::hint::spin_loop();
    }
    thread(&mut b);
    (b - a) as f64 / t.elapsed().as_nanos() as f64
}

fn working_set_mb() -> f64 {
    let mut m = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: m is sized correctly.
    let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) };
    m.WorkingSetSize as f64 / 1_048_576.0
}

fn refresh_hz() -> f64 {
    let mut t = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    // SAFETY: t is sized correctly; None asks for the whole desktop.
    let _ = unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut t) };
    t.rateRefresh.uiNumerator as f64 / t.rateRefresh.uiDenominator.max(1) as f64
}

/// "mean 15.6 p50 15.6 p95 16.1 max 31.3 ms" for a list of intervals in ms.
fn spread(mut ms: Vec<f64>) -> String {
    if ms.is_empty() {
        return "-".into();
    }
    ms.sort_by(f64::total_cmp);
    let at = |p: f64| ms[((ms.len() - 1) as f64 * p).round() as usize];
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    format!("mean {mean:5.2} p50 {:5.2} p95 {:5.2} max {:5.2} ms", at(0.5), at(0.95), at(1.0))
}

/// What one phase cost: CPU, and per surface the frame count, frame intervals and draw times.
fn report(name: &str, wall: Duration, cyc: u64, ghz: f64, frames: &[perf::Frame]) {
    let cpu_ms = cyc as f64 / ghz / 1e6;
    println!("  {name:<6} cpu {cpu_ms:6.1} ms over {:.2} s ({:4.2}% of one core)", wall.as_secs_f64(), cpu_ms / wall.as_secs_f64() / 10.0);
    for surface in ["lane", "bubble", "chat", "bar", "menu"] {
        let f: Vec<_> = frames.iter().filter(|f| f.surface == surface).collect();
        if f.is_empty() {
            continue;
        }
        let gaps: Vec<f64> = f.windows(2).map(|w| (w[1].at - w[0].at).as_secs_f64() * 1000.0).filter(|g| *g < 100.0).collect();
        let draws: Vec<f64> = f.iter().map(|f| f.draw.as_secs_f64() * 1000.0).collect();
        println!("    {surface:<6} {:3} frames | interval {} | draw {}", f.len(), spread(gaps), spread(draws));
    }
}

/// The real face: enter (peek, pause, lean in), a typed bubble, then bye and exit; three times.
fn gdi(ghz: f64) -> anyhow::Result<()> {
    let (tx, _rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    std::thread::sleep(Duration::from_millis(1500));
    let gdi = std::env::var("FOXY_COMPOSITION").is_ok_and(|v| v.trim() == "0");
    let how = if gdi { "GDI + UpdateLayeredWindow (fallback)" } else { "DirectComposition lane, GDI bubble" };
    println!("{how}, working set {:.1} MB", working_set_mb());
    perf::record(true);
    let phase = |name: &str, cmds: Vec<FaceCmd>, secs: f64| {
        let _ = perf::take();
        let (c0, t0) = (cycles(), Instant::now());
        for c in cmds {
            face.send(c);
        }
        std::thread::sleep(Duration::from_secs_f64(secs));
        let frames = perf::take();
        report(name, t0.elapsed(), cycles() - c0, ghz, &frames);
    };
    for round in 1..=3 {
        println!("round {round}");
        phase("enter", vec![FaceCmd::Enter { target: None }], 1.5);
        if round == 1 {
            let r = lane();
            println!("    lane centre on screen: #{:06X}", screen_pixel(r.x + r.w / 2, r.y + r.h / 2));
        }
        phase("say", vec![FaceCmd::Say(TEXT.into())], 2.0);
        phase("idle", vec![], 1.0);
        phase("leave", vec![FaceCmd::Say(String::new()), FaceCmd::Leave], 1.5);
    }
    println!("working set {:.1} MB", working_set_mb());
    face.send(FaceCmd::Quit);
    face.join();
    Ok(())
}

/// Edge switches (right, bottom, left, top), glides along an edge and pose crossfades, each phase measured.
fn edges(ghz: f64) -> anyhow::Result<()> {
    let (tx, _rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    std::thread::sleep(Duration::from_millis(1500));
    // SAFETY: plain metrics queries.
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let at = |x: i32, y: i32| Rect::new(x - 60, y - 20, 120, 40);
    perf::record(true);
    let phase = |name: &str, cmd: FaceCmd, secs: f64| {
        let _ = perf::take();
        let (c0, t0) = (cycles(), Instant::now());
        face.send(cmd);
        std::thread::sleep(Duration::from_secs_f64(secs));
        report(name, t0.elapsed(), cycles() - c0, ghz, &perf::take());
    };
    phase("right", FaceCmd::Enter { target: Some(at(sw * 85 / 100, sh / 2)) }, 1.5);
    phase("glide", FaceCmd::Target(at(sw * 85 / 100, sh / 4)), 1.0);
    phase("pose", FaceCmd::Pose(foxy_core::Pose::Think), 0.6);
    phase("bottom", FaceCmd::Target(at(sw / 2, sh * 80 / 100)), 2.8);
    phase("glide", FaceCmd::Target(at(sw / 3, sh * 80 / 100)), 1.0);
    phase("left", FaceCmd::Target(at(sw * 12 / 100, sh / 2)), 2.8);
    phase("top", FaceCmd::Target(at(sw / 2, sh * 30 / 100)), 2.8);
    phase("leave", FaceCmd::Leave, 1.5);
    face.send(FaceCmd::Quit);
    face.join();
    Ok(())
}

/// How evenly three frame clocks tick for 2 s each: the UI's 15 ms SetTimer, DwmFlush, and
/// DCompositionWaitForCompositorClock (Windows 11), with the CPU each costs.
fn clocks() -> anyhow::Result<()> {
    let ghz = cycles_per_ns();
    let measure = |name: &str, tick: &mut dyn FnMut()| {
        let (c0, t0) = (cycles(), Instant::now());
        let mut last = Instant::now();
        let mut gaps = Vec::new();
        while t0.elapsed() < Duration::from_secs(2) {
            tick();
            gaps.push(last.elapsed().as_secs_f64() * 1000.0);
            last = Instant::now();
        }
        let cpu = (cycles() - c0) as f64 / ghz / 1e6;
        println!("  {name:<28} {:4} ticks | {} | cpu {cpu:.1} ms", gaps.len(), spread(gaps));
    };
    measure("SetTimer(15 ms)", &mut || {
        // SAFETY: a thread timer (no window); the message loop below waits for it.
        unsafe {
            let id = SetTimer(None, 0, 15, None);
            let mut msg = MSG::default();
            loop {
                if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_TIMER {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                } else {
                    windows::Win32::UI::WindowsAndMessaging::WaitMessage().ok();
                }
            }
            let _ = KillTimer(None, id);
        }
    });
    measure("DwmFlush", &mut || {
        // SAFETY: no arguments.
        let _ = unsafe { DwmFlush() };
    });
    match dcomp::compositor_clock() {
        Some(wait) => measure("WaitForCompositorClock", &mut || {
            // SAFETY: no handles; 100 ms timeout.
            unsafe { wait(0, std::ptr::null(), 100) };
        }),
        None => println!("  DCompositionWaitForCompositorClock is not available on this Windows"),
    }
    Ok(())
}

/// GDI and USER objects this process holds.
fn handles() -> (u32, u32) {
    use windows::Win32::System::Threading::{GR_GDIOBJECTS, GR_USEROBJECTS, GetGuiResources};
    // SAFETY: plain queries on our own process.
    unsafe { (GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS), GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS)) }
}

fn private_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX;
    let mut m = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: a properly sized struct passed as the base type.
    let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), m.cb) };
    m.PrivateUsage as f64 / 1_048_576.0
}

/// This process's chat window.
fn chat_window() -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
    let cls: Vec<u16> = "FoxyFacePopup\0".encode_utf16().collect();
    let mut after = None;
    // SAFETY: a class-name search over top-level windows; only our own process's window is taken.
    unsafe {
        while let Ok(h) = FindWindowExW(None, after, windows::core::PCWSTR(cls.as_ptr()), None) {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() {
                return Some(h);
            }
            after = Some(h);
        }
    }
    None
}

/// The chat and the quick bar (a test copy of the state, no history): how fast they open, how fast a new status
/// is painted, a 1,000-message conversation (memory, scrolling), resizing, and whether handles stay flat.
fn chat(ghz: f64) -> anyhow::Result<()> {
    use foxy_core::TaskStatus;
    use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WM_MOUSEWHEEL};
    // SAFETY: set before any other thread starts; process environment only.
    unsafe {
        std::env::set_var("FOXY_INSTANCE", "bench");
        std::env::set_var("FOXY_CHAT_HISTORY", "off");
    }
    // Driven from a shell: never the Alt tap that unlocks the foreground (it would reach the user's window).
    foxy_face::no_input_injection();
    let (tx, _rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    std::thread::sleep(Duration::from_millis(1500));
    perf::record(true);
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    // Open latency: from the command to the first painted frame.
    for (name, open, surface) in [("quick bar", (|| FaceCmd::ShowPopup) as fn() -> FaceCmd, "bar"), ("chat", (|| FaceCmd::ShowChat) as fn() -> FaceCmd, "chat")] {
        let mut lat = Vec::new();
        for _ in 0..6 {
            let _ = perf::take();
            let t0 = Instant::now();
            face.send(open());
            std::thread::sleep(Duration::from_millis(400));
            if let Some(f) = perf::take().iter().find(|f| f.surface == surface) {
                lat.push(ms(f.at - t0));
            }
            face.send(FaceCmd::HidePopup);
            std::thread::sleep(Duration::from_millis(300));
        }
        println!("  open {name:<9} to first frame: {}", spread(lat));
    }
    let (g0, u0) = handles();
    face.send(FaceCmd::ShowChat);
    std::thread::sleep(Duration::from_millis(500));
    face.send(FaceCmd::Busy(true));
    // Status latency: from the event to the paint that shows it.
    let _ = perf::take();
    let (c0, t0) = (cycles(), Instant::now());
    for i in 0..40u32 {
        let st = match i % 4 {
            0 => TaskStatus::Thinking { step: i },
            1 => TaskStatus::Reasoning { step: i, thought: format!("Comparing the two buttons, step {i}") },
            2 => TaskStatus::Writing { step: i },
            _ => TaskStatus::Acting { what: format!("Clicking \u{201c}Button {i}\u{201d}") },
        };
        face.send(FaceCmd::TaskStatus(st));
        std::thread::sleep(Duration::from_millis(150));
    }
    let frames = perf::take();
    let lat: Vec<f64> = frames.iter().filter(|f| f.surface == "status").map(|f| ms(f.draw)).collect();
    println!("  status event to painted: {} ({} of 40 painted)", spread(lat.clone()), lat.len());
    report("status", t0.elapsed(), cycles() - c0, ghz, &frames);
    face.send(FaceCmd::Busy(false));
    // A long conversation.
    let (ws0, pv0) = (working_set_mb(), private_mb());
    for i in 0..500 {
        face.send(FaceCmd::Log(format!("you: question number {i}, could you open Paint and draw a cat?")));
        face.send(FaceCmd::Log(format!("\u{2713} Done: **Paint** is open and the cat is drawn (step {i}). See `Pictures\\cat-{i}.png`.")));
    }
    std::thread::sleep(Duration::from_millis(2500));
    println!("  1,000 messages: working set {ws0:.1} -> {:.1} MB, private {pv0:.1} -> {:.1} MB", working_set_mb(), private_mb());
    if let Some(h) = chat_window() {
        let mut r = RECT::default();
        // SAFETY: our own window.
        let _ = unsafe { GetWindowRect(h, &mut r) };
        let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let _ = perf::take();
        let (c0, t0) = (cycles(), Instant::now());
        for i in 0..90 {
            let delta: i32 = if i < 60 { 120 } else { -120 };
            // SAFETY: a wheel message posted to our own window, at its centre.
            unsafe {
                let _ = PostMessageW(Some(h), WM_MOUSEWHEEL, WPARAM((delta as u16 as usize) << 16), LPARAM(((cy as u16 as isize) << 16) | (cx as u16 as isize)));
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        std::thread::sleep(Duration::from_millis(400));
        report("scroll", t0.elapsed(), cycles() - c0, ghz, &perf::take());
        let (w, hh) = (r.right - r.left, r.bottom - r.top);
        let _ = perf::take();
        let (c0, t0) = (cycles(), Instant::now());
        for i in 0..60 {
            let k = (i as f64 / 59.0 * std::f64::consts::PI * 2.0).sin();
            // SAFETY: our own window, resized like a drag on its corner would.
            unsafe {
                let _ = SetWindowPos(h, None, 0, 0, w + (k * 160.0) as i32, hh + (k * 120.0) as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        std::thread::sleep(Duration::from_millis(300));
        report("resize", t0.elapsed(), cycles() - c0, ghz, &perf::take());
        // SAFETY: as above.
        unsafe {
            let _ = SetWindowPos(h, None, 0, 0, w, hh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    face.send(FaceCmd::HidePopup);
    std::thread::sleep(Duration::from_millis(300));
    let (g1, u1) = handles();
    for i in 0..100 {
        face.send(if i % 2 == 0 { FaceCmd::ShowChat } else { FaceCmd::ShowPopup });
        std::thread::sleep(Duration::from_millis(60));
        face.send(FaceCmd::HidePopup);
        std::thread::sleep(Duration::from_millis(60));
    }
    std::thread::sleep(Duration::from_millis(500));
    let (g2, u2) = handles();
    println!("  handles GDI/USER: start {g0}/{u0}, before the cycles {g1}/{u1}, after 100 open/close {g2}/{u2}");
    perf::record(false);
    face.send(FaceCmd::Quit);
    face.join();
    Ok(())
}

/// The colour on screen at (x, y), as 0xRRGGBB (proves the frame really reached the screen).
fn screen_pixel(x: i32, y: i32) -> u32 {
    use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    // SAFETY: the screen DC is released right after the read.
    unsafe {
        let dc = GetDC(None);
        let c = GetPixel(dc, x, y).0;
        ReleaseDC(None, dc);
        ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
    }
}

/// Right-edge lane of the primary screen, about the size of the medium fox.
fn lane() -> Rect {
    // SAFETY: plain metrics queries.
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let h = (sh as f64 * 0.12) as i32;
    let w = h * 3 / 4;
    Rect::new(sw - w, sh * 45 / 100 - h / 2, w, h)
}

mod dcomp {
    //! A DirectComposition version of the edge peek: the sprite is uploaded once into a composition surface and
    //! the compositor plays the slide (an offset animation) on its own clock. Same lane, same timings.

    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
        ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice, IDCompositionAnimation, IDCompositionDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, LWA_ALPHA, RegisterClassW, SW_SHOWNOACTIVATE,
        SetLayeredWindowAttributes, ShowWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{Interface, w};

    use super::{cycles, lane, report, working_set_mb};

    pub type WaitFn = unsafe extern "system" fn(u32, *const windows::Win32::Foundation::HANDLE, u32) -> u32;

    /// `DCompositionWaitForCompositorClock`, looked up at run time (Windows 11 only).
    pub fn compositor_clock() -> Option<WaitFn> {
        // SAFETY: dcomp.dll is a system library; the symbol has this signature when present.
        unsafe {
            let m = LoadLibraryW(w!("dcomp.dll")).ok()?;
            let f = GetProcAddress(m, windows::core::s!("DCompositionWaitForCompositorClock"))?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, WaitFn>(f))
        }
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: default handling.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// The fox stand-in: an orange rounded blob, premultiplied BGRA.
    fn sprite(w: i32, h: i32) -> Vec<u32> {
        let (cx, cy, rx, ry) = (w as f32 / 2.0, h as f32 / 2.0, w as f32 / 2.0 - 2.0, h as f32 / 2.0 - 2.0);
        (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| {
                let d = ((x as f32 + 0.5 - cx) / rx).powi(2) + ((y as f32 + 0.5 - cy) / ry).powi(2);
                let a = ((1.0 - d) * rx).clamp(0.0, 1.0);
                let a8 = (a * 255.0) as u32;
                (a8 << 24) | ((0xF4 * a8 / 255) << 16) | ((0x7A * a8 / 255) << 8) | (0x1E * a8 / 255)
            })
            .collect()
    }

    /// An offset animation for "hidden" keyframes (fraction of the lane width behind the edge), as linear pieces
    /// 1/240 s apart, eased like the shipping peek (ease-out, pause, overshoot).
    fn slide(device: &IDCompositionDevice, w: f32) -> windows::core::Result<IDCompositionAnimation> {
        let hidden = |t: f64| -> f64 {
            let ease_out = |x: f64| 1.0 - (1.0 - x).powi(3);
            let back = |x: f64| {
                let c = 1.70158;
                1.0 + (c + 1.0) * (x - 1.0).powi(3) + c * (x - 1.0).powi(2)
            };
            match t {
                t if t < 0.28 => 1.0 - 0.36 * ease_out(t / 0.28),
                t if t < 0.62 => 0.64,
                t if t < 1.08 => 0.64 * (1.0 - back((t - 0.62) / 0.46)),
                _ => 0.0,
            }
        };
        // SAFETY: plain COM calls on a live device.
        unsafe {
            let a = device.CreateAnimation()?;
            let step = 1.0 / 240.0;
            let mut t = 0.0;
            while t < 1.08 {
                let (v0, v1) = (hidden(t) * w as f64, hidden(t + step) * w as f64);
                a.AddCubic(t, v0 as f32, ((v1 - v0) / step) as f32, 0.0, 0.0)?;
                t += step;
            }
            a.End(1.08, 0.0)?;
            Ok(a)
        }
    }

    pub fn run(ghz: f64) -> anyhow::Result<()> {
        let r = lane();
        let ws0 = working_set_mb();
        let t0 = Instant::now();
        // SAFETY: standard window + D3D11 + DirectComposition setup; every object lives until the end of run.
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hinst.into(), lpszClassName: w!("FoxyBenchDComp"), ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("FoxyBenchDComp"),
                w!(""),
                WS_POPUP,
                r.x,
                r.y,
                r.w,
                r.h,
                None,
                None,
                Some(hinst.into()),
                None,
            )?;
            // A layered window with no redirection bitmap: click-through, and shows only the composition.
            SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA)?;
            let mut d3d: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            // `dcomp warp` uses the software rasterizer instead of the GPU driver.
            let warp = std::env::args().nth(2).as_deref() == Some("warp");
            D3D11CreateDevice(
                None,
                if warp { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE },
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut ctx),
            )?;
            let (d3d, ctx) = (d3d.unwrap(), ctx.unwrap());
            let dxgi: IDXGIDevice = d3d.cast()?;
            let device: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let visual = device.CreateVisual()?;
            let surface = device.CreateSurface(r.w as u32, r.h as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            let mut off = POINT::default();
            let tex: ID3D11Texture2D = surface.BeginDraw(None, &mut off)?;
            let px = sprite(r.w, r.h);
            let b = D3D11_BOX { left: off.x as u32, top: off.y as u32, front: 0, right: (off.x + r.w) as u32, bottom: (off.y + r.h) as u32, back: 1 };
            ctx.UpdateSubresource(&tex, 0, Some(&b), px.as_ptr().cast(), (r.w * 4) as u32, 0);
            surface.EndDraw()?;
            visual.SetContent(&surface)?;
            visual.SetOffsetX2(r.w as f32)?;
            target.SetRoot(&visual)?;
            device.Commit()?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let setup = t0.elapsed();
            println!(
                "DirectComposition prototype: setup {:.0} ms, working set {ws0:.1} -> {:.1} MB",
                setup.as_secs_f64() * 1000.0,
                working_set_mb()
            );
            for round in 1..=3 {
                println!("round {round}");
                let (c0, t) = (cycles(), Instant::now());
                visual.SetOffsetX2(r.w as f32)?;
                visual.SetOffsetX(&slide(&device, r.w as f32)?)?;
                device.Commit()?;
                std::thread::sleep(Duration::from_millis(1500));
                report("enter", t.elapsed(), cycles() - c0, ghz, &[]);
                println!("    lane centre on screen: #{:06X} (the stand-in is #F47A1E)", super::screen_pixel(r.x + r.w / 2, r.y + r.h / 2));
                let s = device.GetFrameStatistics()?;
                let rate = s.currentCompositionRate.Numerator as f64 / s.currentCompositionRate.Denominator.max(1) as f64;
                println!("    compositor plays the slide at {rate:.1} Hz (vsync); the app draws no frames");
                let (c0, t) = (cycles(), Instant::now());
                visual.SetOffsetX2(r.w as f32)?;
                device.Commit()?;
                std::thread::sleep(Duration::from_millis(300));
                report("hide", t.elapsed(), cycles() - c0, ghz, &[]);
            }
            println!("working set {:.1} MB", working_set_mb());
            drop((visual, target, device));
            let _ = DestroyWindow(hwnd);
        }
        Ok(())
    }
}
