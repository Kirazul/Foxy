//! A tour of the on-screen fox, checked and photographed.
//!
//! `cargo run -p foxy-face --example ui_tour -- fox <dark|light> <dir>`: hover, click (hop, then the chat),
//! drag-and-snap onto each edge (no leftover pixels where he was carried, the place saved), the right-click menu,
//! that his hit window covers only him, and the CPU he uses while he sits still.
//!
//! `cargo run -p foxy-face --example ui_tour -- relaunch <foxy.exe> <dir>`: starts a separate test copy of Foxy
//! (`FOXY_INSTANCE=tour`: its own lock and signal, never the user's running Foxy; wake word off, its own
//! shortcuts), launches it a second time, checks that the second one exits at once and the first one peeks out
//! with the "already here" bubble, clicks him (the chat opens), and measures its idle CPU and memory.
//!
//! Clicks and drags are window messages to the tour's own windows, never input to other apps. The only real
//! input is moving the mouse pointer onto the fox (for the hover), after checking the window under that point
//! is the tour's own fox; the pointer is put back afterwards.

use std::time::{Duration, Instant};

use foxy_face::{Face, FaceCmd};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetCursorPos, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    SendMessageW, SetCursorPos, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WindowFromPoint,
};
use windows::core::BOOL;

const MK_LBUTTON: usize = 1;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: plain query.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Visible top-level windows of `pid` with this class.
fn windows_of(pid: u32, class: &str) -> Vec<HWND> {
    struct Find {
        pid: u32,
        class: String,
        out: Vec<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the Find passed below, alive for the whole enumeration.
        let f = unsafe { &mut *(lp.0 as *mut Find) };
        let mut buf = [0u16; 64];
        // SAFETY: plain queries with valid buffers.
        let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
        if pid_of(h) == f.pid && String::from_utf16_lossy(&buf[..n]) == f.class && unsafe { IsWindowVisible(h) }.as_bool() {
            f.out.push(h);
        }
        BOOL(1)
    }
    let mut f = Find { pid, class: class.into(), out: Vec::new() };
    // SAFETY: the callback only touches f.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut _ as isize));
    }
    f.out
}

fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: valid out-pointer.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    r
}

/// The screen inside `r` as the user sees it (layered windows included).
fn grab(r: RECT) -> (i32, i32, Vec<u32>) {
    let (w, h) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
    // SAFETY: a screen DC and a DIB we own, released before returning.
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(dc, bmp.into());
        let _ = BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
        let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        (w, h, px)
    }
}

fn save_bmp(path: &str, w: i32, h: i32, px: &[u32]) {
    let mut f = Vec::new();
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&((54 + px.len() * 4) as u32).to_le_bytes());
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&w.to_le_bytes());
    f.extend_from_slice(&(-h).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0; 24]);
    for p in px {
        f.extend_from_slice(&p.to_le_bytes());
    }
    let _ = std::fs::write(path, f);
}

fn shot(dir: &str, name: &str, r: RECT) {
    let (w, h, px) = grab(r);
    save_bmp(&format!("{dir}/{name}.bmp"), w, h, &px);
}

fn overlaps(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn around(r: RECT, pad: i32) -> RECT {
    RECT { left: r.left - pad, top: r.top - pad, right: r.right + pad, bottom: r.bottom + pad }
}

/// Share of pixels that differ by more than a little between two grabs of the same place.
fn changed(a: &[u32], b: &[u32]) -> f64 {
    let diff = |x: u32, y: u32| (0..3).any(|k| ((x >> (8 * k)) & 255).abs_diff((y >> (8 * k)) & 255) > 24);
    a.iter().zip(b).filter(|&(&x, &y)| diff(x, y)).count() as f64 / a.len().max(1) as f64
}

fn client_lp(h: HWND, (x, y): (i32, i32)) -> LPARAM {
    let r = rect_of(h);
    let (cx, cy) = (x - r.left, y - r.top);
    LPARAM((((cy as u16 as u32) << 16) | cx as u16 as u32) as isize)
}

/// A mouse message to the fox's window, at a screen point (handled before this returns).
fn send(h: HWND, msg: u32, wp: usize, at: (i32, i32)) {
    // SAFETY: a mouse message to our own window.
    unsafe { SendMessageW(h, msg, Some(WPARAM(wp)), Some(client_lp(h, at))) };
}

fn center(r: RECT) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn ft(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}

/// CPU time (user + kernel) of a process, in 100 ns units.
fn cpu_of(process: windows::Win32::Foundation::HANDLE) -> u64 {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // SAFETY: valid out-pointers, a process handle with query rights.
    let _ = unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) };
    ft(k) + ft(u)
}

/// (working set, private bytes) in MB.
fn memory_of(process: windows::Win32::Foundation::HANDLE) -> (f64, f64) {
    let mut m = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: a properly sized struct passed as the base type.
    let _ = unsafe { GetProcessMemoryInfo(process, (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), m.cb) };
    (m.WorkingSetSize as f64 / 1048576.0, m.PrivateUsage as f64 / 1048576.0)
}

/// CPU share of one core used over `secs` while nothing happens.
fn idle_cpu(process: windows::Win32::Foundation::HANDLE, secs: f64) -> f64 {
    let threads = thread_times(process);
    let a = cpu_of(process);
    std::thread::sleep(Duration::from_secs_f64(secs));
    let cpu = (cpu_of(process) - a) as f64 / 1e7 / secs * 100.0;
    if cpu >= 0.5 {
        // Which threads used it.
        for (id, (t, name)) in thread_times(process) {
            let used = t.saturating_sub(threads.get(&id).map_or(0, |x| x.0)) as f64 / 1e4;
            if used >= 5.0 {
                println!("  thread {id} {name:?}: {used:.0} ms");
            }
        }
    }
    cpu
}

/// CPU time (100 ns) and description of each thread of this process.
fn thread_times(process: windows::Win32::Foundation::HANDLE) -> std::collections::HashMap<u32, (u64, String)> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{GetThreadDescription, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    let mut out = std::collections::HashMap::new();
    // SAFETY: plain query.
    let me = unsafe { windows::Win32::System::Threading::GetProcessId(process) };
    // SAFETY: a snapshot we close; thread handles opened for queries and closed.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return out };
        let mut e = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut ok = Thread32First(snap, &mut e).is_ok();
        while ok {
            if e.th32OwnerProcessID == me
                && let Ok(h) = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, e.th32ThreadID)
            {
                let (mut c, mut x, mut k, mut u) = Default::default();
                let _ = GetThreadTimes(h, &mut c, &mut x, &mut k, &mut u);
                let name = GetThreadDescription(h).ok().map(|p| { let s = p.to_string().unwrap_or_default(); let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(p.0.cast()))); s }).unwrap_or_default();
                out.insert(e.th32ThreadID, (ft(k) + ft(u), name));
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
            ok = Thread32Next(snap, &mut e).is_ok();
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    out
}

struct Checks(Vec<String>);

impl Checks {
    fn check(&mut self, ok: bool, what: &str) {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.0.push(what.to_string());
        }
    }
}

fn wait_for(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if f() {
            return true;
        }
        pause(30);
    }
    f()
}

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide setting before any window exists.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("fox") => fox_tour(args.get(1).map_or("dark", String::as_str), args.get(2).map_or(".", String::as_str))?,
        Some("notice") => notice_tour(args.get(1).map_or("dark", String::as_str), args.get(2).map_or(".", String::as_str))?,
        Some("relaunch") => relaunch(args.get(1).map(String::as_str).unwrap_or_default(), args.get(2).map_or(".", String::as_str))?,
        _ => {
            eprintln!("usage: ui_tour fox <dark|light> <dir> | ui_tour notice <dark|light> <dir> | ui_tour relaunch <foxy.exe> <dir>");
            2
        }
    };
    std::process::exit(code);
}

/// Foxy's own notice (in place of the system message box): shown, photographed, closed with Enter, gone.
fn notice_tour(theme: &str, dir: &str) -> anyhow::Result<i32> {
    std::fs::create_dir_all(dir)?;
    // SAFETY: set before any other thread starts; process environment only.
    unsafe {
        std::env::set_var("FOXY_THEME", theme);
        std::env::set_var("FOXY_SHOW_IN_CAPTURE", "1");
    }
    let me = std::process::id();
    let (dir2, theme2) = (dir.to_string(), theme.to_string());
    let checker = std::thread::spawn(move || {
        let mut c = Checks(Vec::new());
        let up = wait_for(2000, || !windows_of(me, "FoxyFaceNotice").is_empty());
        c.check(up, "the notice shows");
        if let Some(&h) = windows_of(me, "FoxyFaceNotice").first() {
            pause(400);
            shot(&dir2, &format!("{theme2}-notice"), around(rect_of(h), 0));
            // SAFETY: a key posted to our own window.
            unsafe {
                let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(0x0D), LPARAM(0));
            }
        }
        c
    });
    let t0 = Instant::now();
    foxy_face::notice("Foxy is already running. Press Win+Shift+F or click him at the edge of your screen.");
    let mut c = checker.join().map_err(|_| anyhow::anyhow!("checker"))?;
    c.check(t0.elapsed() < Duration::from_secs(5), "Enter closes it and the call returns");
    c.check(windows_of(me, "FoxyFaceNotice").is_empty(), "nothing of it stays");
    println!("{}", if c.0.is_empty() { "PASS" } else { "FAIL" });
    Ok(i32::from(!c.0.is_empty()))
}

fn fox_tour(theme: &str, dir: &str) -> anyhow::Result<i32> {
    std::fs::create_dir_all(dir)?;
    // Process environment only, never the user's saved settings.
    // SAFETY: set before any other thread starts.
    unsafe {
        std::env::set_var("FOXY_INSTANCE", "tour");
        std::env::set_var("FOXY_THEME", theme);
        std::env::set_var("FOXY_CHAT_HISTORY", "off");
        std::env::set_var("FOXY_SHOW_IN_CAPTURE", "1");
    }
    // Driven from a shell: never the Alt tap that unlocks the foreground (it would reach the user's window).
    foxy_face::no_input_injection();
    let me = std::process::id();
    let mut c = Checks(Vec::new());
    let (tx, _rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let fox = |c: &mut Checks, what: &str| -> Option<HWND> {
        let found = wait_for(2500, || !windows_of(me, "FoxyFaceFox").is_empty());
        c.check(found, &format!("{what}: the fox takes the pointer (his hit window is up)"));
        windows_of(me, "FoxyFaceFox").first().copied()
    };

    face.send(FaceCmd::Enter { target: None });
    pause(1600);
    let Some(hit) = fox(&mut c, "sitting") else { return finish(face, c) };
    let r = rect_of(hit);
    let lane = windows_of(me, "FoxyFaceLane").first().map(|&h| rect_of(h));
    println!("hit window {}x{} at {},{}", r.right - r.left, r.bottom - r.top, r.left, r.top);
    if let Some(l) = lane {
        let (lw, lh) = (l.right - l.left, l.bottom - l.top);
        println!("lane strip {lw}x{lh}");
    }
    let (hw, hh) = (r.right - r.left, r.bottom - r.top);
    c.check(hw > 20 && hh > 20 && hw < 600 && hh < 600, "the hit window is about the fox's size, not the lane's");
    shot(dir, &format!("{theme}-01-sitting"), around(r, 60));

    // CPU while he sits still: nothing animates, nothing polls.
    // SAFETY: our own process pseudo-handle.
    let me_h = unsafe { GetCurrentProcess() };
    let mut cpu = idle_cpu(me_h, 4.0);
    if cpu >= 0.5 {
        // CPU time is counted in 15.6 ms ticks, and a busy desktop can bill a stray one: measure once more.
        println!("idle: {cpu:.2}% on the first measure; again:");
        cpu = idle_cpu(me_h, 4.0);
    }
    let (ws, private) = memory_of(me_h);
    println!("idle: {cpu:.2}% of one core over 4 s; working set {ws:.1} MB, private {private:.1} MB");
    c.check(cpu < 0.5, "idle CPU is about zero while he sits still");

    // Hover: the real pointer onto him (after checking the window there is the tour's own fox).
    let mut saved = POINT::default();
    // SAFETY: valid out-pointer.
    let _ = unsafe { GetCursorPos(&mut saved) };
    let target = center(r);
    // SAFETY: plain query.
    let under = unsafe { WindowFromPoint(POINT { x: target.0, y: target.1 }) };
    if under == hit && pid_of(under) == me {
        // SAFETY: moves the pointer only (no click, no key), onto our own window.
        let _ = unsafe { SetCursorPos(target.0, target.1) };
        pause(450);
        shot(dir, &format!("{theme}-02-hover"), around(r, 60));
        println!("hover: pointer rests on the fox (see {theme}-02-hover)");
    } else {
        println!("hover skipped: the window under the fox's centre isn't the tour's fox");
    }

    // Click: a hop, then the chat.
    send(hit, WM_LBUTTONDOWN, MK_LBUTTON, target);
    send(hit, WM_LBUTTONUP, 0, target);
    pause(110);
    shot(dir, &format!("{theme}-03-click-hop"), around(r, 60));
    let chat = wait_for(1500, || !windows_of(me, "FoxyFacePopup").is_empty());
    c.check(chat, "a click on the fox opens the chat");
    if let Some(&p) = windows_of(me, "FoxyFacePopup").first() {
        let pr = rect_of(p);
        c.check(pr.bottom - pr.top > 300, "it is the full chat");
        shot(dir, &format!("{theme}-04-chat-from-click"), around(pr, 8));
    }
    face.send(FaceCmd::HidePopup);
    pause(500);

    // Drag-and-snap onto each edge.
    let wa = {
        let m = foxy_face_monitor_work(target);
        RECT { left: m.0, top: m.1, right: m.2, bottom: m.3 }
    };
    let (ww, wh) = (wa.right - wa.left, wa.bottom - wa.top);
    let spots = [
        ("left", (wa.left + 30, wa.top + wh * 2 / 5)),
        ("top", (wa.left + ww * 2 / 5, wa.top + 30)),
        ("bottom", (wa.left + ww / 3, wa.bottom - 30)),
        ("right", (wa.right - 30, wa.top + wh * 45 / 100)),
    ];
    for (i, (edge, to)) in spots.iter().enumerate() {
        let Some(hit) = fox(&mut c, &format!("before the drag to the {edge}")) else { break };
        let from = center(rect_of(hit));
        // The middle of the way, before he is carried through it.
        let mid = ((from.0 + to.0) / 2, (from.1 + to.1) / 2);
        let probe = RECT { left: mid.0 - 160, top: mid.1 - 160, right: mid.0 + 160, bottom: mid.1 + 160 };
        let (_, _, before) = grab(probe);
        send(hit, WM_LBUTTONDOWN, MK_LBUTTON, from);
        let steps = 40;
        for s in 1..=steps {
            let t = s as f64 / steps as f64;
            let p = (from.0 + ((to.0 - from.0) as f64 * t) as i32, from.1 + ((to.1 - from.1) as f64 * t) as i32);
            send(hit, WM_MOUSEMOVE, MK_LBUTTON, p);
            pause(12);
            if s == steps / 2 {
                shot(dir, &format!("{theme}-05-{i}-drag-to-{edge}"), around(rect_of(hit), 30));
            }
        }
        send(hit, WM_LBUTTONUP, 0, *to);
        pause(1400);
        let (_, _, after) = grab(probe);
        // Nothing of ours stays where he was carried (the desktop under it may change by itself, so the pixel
        // difference is only reported).
        let stays: Vec<String> = ["FoxyFaceFox", "FoxyFaceBubble", "FoxyFaceCard", "FoxyFacePopup"]
            .into_iter()
            .filter(|cl| windows_of(me, cl).into_iter().any(|h| overlaps(rect_of(h), probe)))
            .map(String::from)
            .collect();
        println!("{edge}: {:.2}% of the pixels where he was carried changed", changed(&before, &after) * 100.0);
        c.check(stays.is_empty(), &format!("{edge}: nothing of his stays where he was carried {stays:?}"));
        let Some(hit) = fox(&mut c, &format!("snapped to the {edge}")) else { break };
        let hr = rect_of(hit);
        let touches = match *edge {
            "left" => hr.left <= wa.left + 2,
            "top" => hr.top <= wa.top + 2,
            "bottom" => hr.bottom >= wa.bottom - 2,
            _ => hr.right >= wa.right - 2,
        };
        c.check(touches, &format!("he snapped onto the {edge} edge"));
        shot(dir, &format!("{theme}-06-{i}-snapped-{edge}"), around(hr, 80));
        let saved_place = foxy_place();
        c.check(saved_place.as_deref().is_some_and(|p| p.starts_with(edge)), &format!("the place is saved: {saved_place:?}"));
    }

    // The right-click menu (modal): photograph it, then close it.
    if let Some(hit) = fox(&mut c, "before the menu") {
        let at = center(rect_of(hit));
        // SAFETY: a posted message to our own window (the menu is modal, so not sent).
        unsafe {
            let _ = PostMessageW(Some(hit), WM_RBUTTONUP, WPARAM(0), client_lp(hit, at));
        }
        let menu = wait_for(1500, || !windows_of(me, "FoxyFaceMenu").is_empty());
        c.check(menu, "right-click shows the fox's menu");
        let mut spot = None;
        if let Some(&m) = windows_of(me, "FoxyFaceMenu").first() {
            pause(300);
            spot = Some(around(rect_of(m), 0));
            shot(dir, &format!("{theme}-07-menu"), around(rect_of(m), 12));
            // SAFETY: keys posted to our own menu window.
            unsafe {
                let _ = PostMessageW(Some(m), WM_KEYDOWN, WPARAM(0x28), LPARAM(0)); // Down: focus the first item
                pause(120);
                shot(dir, &format!("{theme}-07-menu-focus"), around(rect_of(m), 12));
                let _ = PostMessageW(Some(m), WM_KEYDOWN, WPARAM(0x1B), LPARAM(0)); // Esc
            }
        }
        c.check(wait_for(1500, || windows_of(me, "FoxyFaceMenu").is_empty()), "Esc closes the menu");
        // Again, closed by a press outside the card (in its shadow margin).
        // SAFETY: as above.
        unsafe {
            let _ = PostMessageW(Some(hit), WM_RBUTTONUP, WPARAM(0), client_lp(hit, at));
        }
        if wait_for(1500, || !windows_of(me, "FoxyFaceMenu").is_empty())
            && let Some(&m) = windows_of(me, "FoxyFaceMenu").first()
        {
            // SAFETY: as above; (2, 2) is in the shadow, outside the card.
            unsafe {
                let _ = PostMessageW(Some(m), WM_LBUTTONDOWN, WPARAM(MK_LBUTTON), LPARAM(2 | (2 << 16)));
            }
        }
        c.check(wait_for(1500, || windows_of(me, "FoxyFaceMenu").is_empty()), "a press outside closes the menu");
        if let Some(r) = spot {
            pause(200);
            let over = ["FoxyFaceMenu", "FoxyFaceBubble", "FoxyFaceCard", "FoxyFacePopup"]
                .iter()
                .flat_map(|cls| windows_of(me, cls))
                .filter(|&h| unsafe { IsWindowVisible(h).as_bool() })
                .any(|h| overlaps(rect_of(h), r));
            c.check(!over, "no frame of the menu is left on screen");
        }
    }

    // A bubble next to him, then he leaves: nothing of him stays on screen.
    face.send(FaceCmd::Say("Done. **Three files** are in `Downloads`.".into()));
    pause(1500);
    if let Some(&b) = windows_of(me, "FoxyFaceBubble").first() {
        shot(dir, &format!("{theme}-08-bubble"), around(rect_of(b), 120));
    }
    let area = windows_of(me, "FoxyFaceFox").first().map(|&h| around(rect_of(h), 40));
    face.send(FaceCmd::Leave);
    pause(1800);
    c.check(windows_of(me, "FoxyFaceFox").is_empty(), "his hit window goes with him");
    if let Some(a) = area {
        shot(dir, &format!("{theme}-09-gone"), a);
    }

    // SAFETY: plain moves of the pointer back where it was.
    let _ = unsafe { SetCursorPos(saved.x, saved.y) };
    finish(face, c)
}

/// The work area (l, t, r, b) of the monitor at a point.
fn foxy_face_monitor_work(p: (i32, i32)) -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: plain queries with a properly sized struct.
    unsafe {
        let m = MonitorFromPoint(POINT { x: p.0, y: p.1 }, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(m, &mut mi);
    }
    (mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom)
}

/// The test copy's saved fox place (HKCU\Software\Foxy\Test\tour).
fn foxy_place() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = vec![0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buf is valid for `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &windows::core::HSTRING::from("Software\\Foxy\\Test\\tour"),
            &windows::core::HSTRING::from("FoxPlace"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

fn finish(face: Face, c: Checks) -> anyhow::Result<i32> {
    face.send(FaceCmd::Quit);
    face.join();
    if c.0.is_empty() {
        println!("PASS");
        Ok(0)
    } else {
        println!("FAIL: {}", c.0.join("; "));
        Ok(1)
    }
}

fn relaunch(exe: &str, dir: &str) -> anyhow::Result<i32> {
    std::fs::create_dir_all(dir)?;
    let mut c = Checks(Vec::new());
    let start = || {
        std::process::Command::new(exe)
            .env("FOXY_INSTANCE", "tour")
            .env("FOXY_WAKE_WORD", "0")
            .env("FOXY_SOUNDS", "0")
            .env("FOXY_CHAT_HISTORY", "off")
            .env("FOXY_SHOW_IN_CAPTURE", "1")
            .env("FOXY_HOTKEY", "Ctrl+Alt+Shift+F9")
            .env("FOXY_VOICE_HOTKEY", "Ctrl+Alt+Shift+F10")
            .spawn()
    };
    let mut first = start()?;
    let pid = first.id();
    // Let it start and finish any greeting.
    pause(std::env::var("TOUR_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(9000));
    let t0 = Instant::now();
    let mut second = start()?;
    let status = second.wait()?;
    let took = t0.elapsed();
    println!("second launch exited with {status} after {} ms (process start included)", took.as_millis());
    c.check(status.success() && took < Duration::from_millis(1500), "the second launch exits at once");
    for k in 0..12 {
        let seen: Vec<&str> = ["FoxyFaceLane", "FoxyFaceFox", "FoxyFaceBubble", "FoxyFacePopup", "FoxyFaceWelcome"]
            .into_iter()
            .filter(|c| !windows_of(pid, c).is_empty())
            .collect();
        println!("t+{}ms: {seen:?}", k * 250);
        pause(250);
    }
    let bubble = wait_for(3000, || !windows_of(pid, "FoxyFaceBubble").is_empty());
    c.check(bubble, "the running Foxy says he's already here");
    pause(1800);
    if let Some(&b) = windows_of(pid, "FoxyFaceBubble").first() {
        let br = rect_of(b);
        let fr = windows_of(pid, "FoxyFaceFox").first().map(|&h| rect_of(h)).unwrap_or(br);
        let all = RECT { left: br.left.min(fr.left) - 30, top: br.top.min(fr.top) - 30, right: br.right.max(fr.right) + 30, bottom: br.bottom.max(fr.bottom) + 30 };
        shot(dir, "relaunch-01-already-here", all);
    }
    // Clicking him opens the chat.
    if let Some(&hit) = windows_of(pid, "FoxyFaceFox").first() {
        let at = center(rect_of(hit));
        send(hit, WM_LBUTTONDOWN, MK_LBUTTON, at);
        send(hit, WM_LBUTTONUP, 0, at);
        let chat = wait_for(2000, || !windows_of(pid, "FoxyFacePopup").is_empty());
        c.check(chat, "clicking him opens the chat");
        if let Some(&p) = windows_of(pid, "FoxyFacePopup").first() {
            pause(400);
            shot(dir, "relaunch-02-chat", around(rect_of(p), 8));
        }
    } else {
        c.check(false, "the running Foxy's fox takes clicks");
    }
    // Idle CPU and memory of the running copy.
    // SAFETY: query rights on the child we started; closed below.
    if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        pause(25_000);
        let cpu = idle_cpu(h, 10.0);
        let (ws, private) = memory_of(h);
        println!("running Foxy idle: {cpu:.2}% of one core over 10 s; working set {ws:.1} MB, private {private:.1} MB");
        c.check(cpu < 1.0, "the running Foxy is idle at about 0% CPU");
        // SAFETY: our handle.
        let _ = unsafe { CloseHandle(h) };
    }
    // Only the copy this tour started is stopped.
    let _ = first.kill();
    let _ = first.wait();
    if c.0.is_empty() {
        println!("PASS");
        Ok(0)
    } else {
        println!("FAIL: {}", c.0.join("; "));
        Ok(1)
    }
}
