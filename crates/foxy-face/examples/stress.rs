//! Live stress test: no Foxy window may ever stay on screen empty (a window is hidden, or visible with its content
//! painted). Drives the face's own windows hard (rapid toggles, open/close/reopen during fades, the focus moving to
//! another window of this process, the capture shield raised and dropped in a loop, DPI changes) and after each
//! sequence checks every visible window of this process twice: on screen (a capture of its rect) and in the
//! face's watchdog. Three deliberately unpainted control windows prove that the screen check catches the shapes
//! users reported (the dark rounded bar, the bare 1-px frame) and an invisible layered window.
//!
//! Run (about a minute; it never sends real keys or clicks, only messages to its own windows, but its windows take
//! the foreground now and then, as the hotkey does, so keys typed meanwhile go to them):
//! `cargo run -p foxy-face --example stress -- <dir for screenshots>`
//! Exits non-zero if any check fails.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use foxy_face::{Face, FaceCmd, FaceEvent};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SHOW_WINDOW_CMD, SW_HIDE, SW_SHOWNOACTIVATE, SendMessageW, SetForegroundWindow, ShowWindow, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_PAINT, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

#[derive(Debug, Clone)]
struct Win {
    hwnd: isize,
    class: String,
    rect: RECT,
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: plain query.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Every visible top-level window of this process.
fn ours() -> Vec<Win> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the Vec passed below, alive for the whole enumeration.
        let out = unsafe { &mut *(lp.0 as *mut Vec<Win>) };
        // SAFETY: plain queries with valid buffers.
        if pid_of(h) == std::process::id() && unsafe { IsWindowVisible(h) }.as_bool() {
            let mut buf = [0u16; 128];
            let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
            let mut r = RECT::default();
            let _ = unsafe { GetWindowRect(h, &mut r) };
            out.push(Win { hwnd: h.0 as isize, class: String::from_utf16_lossy(&buf[..n]), rect: r });
        }
        BOOL(1)
    }
    let mut v: Vec<Win> = Vec::new();
    // SAFETY: the callback only touches v.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// The screen inside `r` as the user sees it (layered windows included).
fn grab(r: RECT) -> (i32, i32, Vec<u32>) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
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
    let size = 54 + px.len() * 4;
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&(size as u32).to_le_bytes());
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

/// Share of pixels (inside a margin) within ±3 of one of `colors` (0xRRGGBB).
fn share(w: i32, h: i32, px: &[u32], colors: &[u32]) -> f64 {
    let m = 8.min(w / 4).min(h / 4);
    let (mut hit, mut all) = (0usize, 0usize);
    for y in m..h - m {
        for x in m..w - m {
            let p = px[(y * w + x) as usize] & 0xFFFFFF;
            all += 1;
            if colors.iter().any(|&c| {
                let d = |s: u32| (((p >> s) & 0xFF) as i32 - ((c >> s) & 0xFF) as i32).abs();
                d(0) <= 3 && d(8) <= 3 && d(16) <= 3
            }) {
                hit += 1;
            }
        }
    }
    hit as f64 / all.max(1) as f64
}

const DARK: [u32; 2] = [0x262624, 0x30302E];
// The bubble: light, or the raised dark surface in dark mode.
const BUBBLE: [u32; 2] = [0xFAF9F5, 0x30302E];

/// What a painted window of this class mostly shows (dark theme) and the least share of it, or None for windows
/// without a check (the fox, his cursor, the lane: sprites that are mostly transparent).
fn expected(class: &str) -> Option<(&'static [u32], f64)> {
    match class {
        "FoxyFacePopup" | "FoxyFaceSettings" | "FoxyFaceWelcome" | "FoxyFaceCard" | "StressControlA" | "StressControlB" => {
            Some((&DARK, 0.25))
        }
        "FoxyFaceBubble" | "StressControlC" => Some((&BUBBLE, 0.15)),
        _ => None,
    }
}

struct Run {
    out: String,
    failures: Vec<String>,
    shots: usize,
}

impl Run {
    /// Check every visible window of this process: on screen it must show its content; the watchdog must not
    /// see any window open-but-unpainted or on-screen-but-closed. Control windows must fail the screen check.
    fn check(&mut self, tag: &str) {
        let mut line = Vec::new();
        for w in ours() {
            let Some((colors, min)) = expected(&w.class) else { continue };
            let control = w.class.starts_with("StressControl");
            let (ww, hh, px) = grab(w.rect);
            if ww <= 16 || hh <= 16 {
                continue;
            }
            let s = share(ww, hh, &px, colors);
            line.push(format!("{}={:.2}", w.class.trim_start_matches("FoxyFace"), s));
            if (s >= min) == control {
                let what = if control { "control window passed as painted (the check is blind)" } else { "VISIBLE BUT EMPTY" };
                self.failures.push(format!("{tag}: {} {}x{} share {:.2}: {what}", w.class, ww, hh, s));
            }
            self.shots += 1;
            save_bmp(&format!("{}/{tag}-{}.bmp", self.out, w.class), ww, hh, &px);
        }
        for g in foxy_face::guard::last_round() {
            let bad = match (g.on_screen, g.open) {
                (true, Some(false)) => Some("on screen while closed"),
                (true, Some(true)) if !g.painted => Some("open but not painted"),
                (false, Some(true)) => Some("open but hidden"),
                _ => None,
            };
            if let Some(b) = bad {
                self.failures.push(format!("{tag}: watchdog saw the {} {b}", g.name));
            }
        }
        println!("{tag:<26} {}", if line.is_empty() { "(nothing visible)".into() } else { line.join("  ") });
    }
}

/// While `f` runs, raise and drop the capture shield in a loop on another thread (as Foxy's screenshots do).
fn with_shield_storm(f: impl FnOnce()) {
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let shield = foxy_core::capture_shield::raise();
                // A real screen copy while shielded, as Foxy's screenshots do.
                let _ = grab(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
                pause(35);
                drop(shield);
                pause(45);
            }
        });
        f();
        stop.store(true, Ordering::Relaxed);
    });
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The visible window of this process with this class.
fn find(class: &str) -> Option<HWND> {
    ours().into_iter().find(|w| w.class == class).map(|w| HWND(w.hwnd as *mut _))
}

// --- Driving the chat with messages to its own windows ---------------------------------------------------------

fn clip_get() -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    // SAFETY: the clipboard is opened and closed here; the handle is read while locked.
    unsafe {
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                let text = GetClipboardData(13).ok().and_then(|h| {
                    let g = windows::Win32::Foundation::HGLOBAL(h.0);
                    let p = GlobalLock(g) as *const u16;
                    if p.is_null() {
                        return None;
                    }
                    let n = (0..).take_while(|&i| *p.add(i) != 0).count();
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                    let _ = GlobalUnlock(g);
                    Some(s)
                });
                let _ = CloseClipboard();
                return text;
            }
            pause(10);
        }
    }
    None
}

fn clip_set(text: &str) {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    let w: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: a moveable block sized for w, handed to the clipboard.
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
                let p = GlobalLock(g) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                    let _ = GlobalUnlock(g);
                    let _ = SetClipboardData(13, Some(windows::Win32::Foundation::HANDLE(g.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

fn send_msg(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    // SAFETY: a window of this process (handled on the face's thread).
    unsafe { SendMessageW(h, msg, Some(WPARAM(wp)), Some(LPARAM(lp))) }.0
}

fn mouse(h: HWND, msg: u32, (x, y): (i32, i32)) {
    send_msg(h, msg, if msg == 0x0201 || msg == 0x0200 { 1 } else { 0 }, ((y as u16 as isize) << 16) | x as u16 as isize);
}

fn click(h: HWND, at: (i32, i32), times: usize) {
    for _ in 0..times {
        mouse(h, 0x0201, at); // WM_LBUTTONDOWN
        mouse(h, 0x0202, at); // WM_LBUTTONUP
        pause(15);
    }
}

fn text_of(h: HWND) -> String {
    let mut buf = [0u16; 2048];
    // SAFETY: valid buffer (WM_GETTEXT to a window of this process).
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn type_text(edit: HWND, s: &str) {
    for u in s.encode_utf16() {
        send_msg(edit, 0x0102, u as usize, 1); // WM_CHAR
    }
}

fn key(edit: HWND, vk: u16) {
    send_msg(edit, 0x0100, vk as usize, 1); // WM_KEYDOWN
}

/// Copy as Ctrl+C does in the input (the character it types).
fn ctrl_c(edit: HWND) {
    send_msg(edit, 0x0102, 0x03, 1);
}

fn window_h(h: HWND) -> i32 {
    let mut r = RECT::default();
    // SAFETY: valid out-pointer.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    r.bottom - r.top
}

fn events(rx: &std::sync::mpsc::Receiver<FaceEvent>, ms: u64) -> Vec<FaceEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut out = Vec::new();
    while let Ok(e) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        out.push(e);
    }
    out
}

fn interact(run: &mut Run, face: &Face, rx: &std::sync::mpsc::Receiver<FaceEvent>) {
    let fails = std::cell::RefCell::new(Vec::new());
    interact_steps(run, &fails, face, rx);
    run.failures.extend(fails.into_inner());
}

fn interact_steps(run: &mut Run, fails: &std::cell::RefCell<Vec<String>>, face: &Face, rx: &std::sync::mpsc::Receiver<FaceEvent>) {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GUITHREADINFO, GetClientRect, GetGUIThreadInfo};
    let fail = |what: String| {
        println!("09 FAIL {what}");
        fails.borrow_mut().push(format!("09: {what}"));
    };
    let ok = |what: &str| println!("09 ok   {what}");
    face.send(FaceCmd::Busy(false));
    face.send(FaceCmd::ShowChat);
    pause(600);
    let _ = events(rx, 50);
    let Some(popup) = find("FoxyFacePopup") else { return fail("the full chat did not open".into()) };
    // SAFETY: plain queries on windows of this process.
    let edit = unsafe { FindWindowExW(Some(popup), None, w!("EDIT"), None) }.unwrap_or_default();
    let mut cr = RECT::default();
    let _ = unsafe { GetClientRect(popup, &mut cr) };
    let dpi = unsafe { GetDpiForWindow(popup) }.max(96) as i32;
    let px = |d: i32| d * dpi / 96;
    // The log, as the chat lays it out: below the 52-DIP header, 16 DIP in from the sides, above the composer.
    let log = RECT { left: px(16), top: px(52), right: cr.right - px(16), bottom: cr.bottom - px(12 + 52 + 8) };

    // Who has the keyboard on the face's thread.
    let tid = unsafe { GetWindowThreadProcessId(popup, None) };
    let mut gi = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    let focused = unsafe { GetGUIThreadInfo(tid, &mut gi) }.is_ok() && gi.hwndFocus == edit;
    println!("09 info the chat has the foreground: {}; its input has the keyboard focus: {focused}", foreground() == popup);

    // Drag across the whole conversation, then Ctrl+C in the input (nothing selected there): every message.
    mouse(popup, 0x0201, (log.left + 2, log.top + 2));
    for k in 1..=8 {
        mouse(popup, 0x0200, (log.left + (log.right - log.left) * k / 8, log.top + (log.bottom - log.top) * k / 8));
    }
    mouse(popup, 0x0202, (log.right - 2, log.bottom - 2));
    // Hover Foxy's reply (its copy button shows) and keep the selection on screen for the capture.
    mouse(popup, 0x0200, (log.left + px(60), log.top + px(70)));
    pause(150);
    run.check("09-chat-selected");
    clip_set("before");
    ctrl_c(edit);
    let all = clip_get().unwrap_or_default();
    if ["open notepad and write a list", "On it. Notes at https://example.com/notes.", "Opening Notepad", "Done"].iter().all(|t| all.contains(t)) {
        ok(&format!("drag-select + Ctrl+C copied the conversation ({} lines)", all.lines().count()));
    } else {
        fail(format!("drag-select + Ctrl+C copied {all:?}"));
    }

    // Triple-click: one whole message. Double-click: one word.
    clip_set("before");
    click(popup, (log.right - px(40), log.top + px(14)), 3);
    ctrl_c(edit);
    let msg = clip_get().unwrap_or_default();
    if msg == "open notepad and write a list" { ok("triple-click selected the whole message") } else { fail(format!("triple-click copied {msg:?}")) }
    pause(600);
    clip_set("before");
    click(popup, (log.right - px(40), log.top + px(14)), 2);
    ctrl_c(edit);
    let word = clip_get().unwrap_or_default();
    if !word.is_empty() && word != "before" && !word.contains(char::is_whitespace) && msg.contains(&word) {
        ok(&format!("double-click selected one word ({word:?})"));
    } else {
        fail(format!("double-click copied {word:?}"));
    }

    // The copy button under Foxy's reply (found by clicking down its column): copies the reply, shows "Copied".
    pause(600);
    clip_set("before");
    let reply = "On it. Notes at https://example.com/notes.";
    let mut y = log.top;
    let mut hit = None;
    while y < log.bottom && hit.is_none() {
        click(popup, (log.left + px(38), y), 1);
        if clip_get().as_deref() == Some(reply) {
            hit = Some(y);
        }
        y += px(4);
    }
    match hit {
        Some(y) => {
            ok(&format!("the copy button under Foxy's reply copied it (at y {y})"));
            pause(100);
            run.check("09-chat-copied");
        }
        None => fail("no copy button under Foxy's reply copied it".into()),
    }

    // Select a message again (the clicks above each left an empty selection, which is no selection).
    pause(600);
    click(popup, (log.right - px(40), log.top + px(14)), 3);
    // Esc first clears the conversation's selection (the chat stays open); Ctrl+C then copies nothing.
    key(edit, 0x1B);
    clip_set("before");
    ctrl_c(edit);
    let open = find("FoxyFacePopup").is_some();
    let after = clip_get().unwrap_or_default();
    if open && after == "before" { ok("Esc cleared the selection and kept the chat open") } else { fail(format!("Esc: open {open}, clipboard {after:?}")) }

    // Typing and Enter: sent, input emptied, the full chat stays.
    // (Cleared first: the chat has the real keyboard now, so anything typed meanwhile lands here too.)
    send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize);
    type_text(edit, "hello world");
    let typed = text_of(edit);
    key(edit, 0x0D);
    let ev = events(rx, 300);
    if typed == "hello world" && ev.contains(&FaceEvent::Submit("hello world".into())) && text_of(edit).is_empty() && find("FoxyFacePopup").is_some() {
        ok("typing + Enter sent the request, emptied the input, kept the full chat");
    } else {
        fail(format!("typing + Enter: typed {typed:?}, events {ev:?}, input after {:?}", text_of(edit)));
    }

    // Up in the empty input recalls it; Down goes back to empty; Up never replaces a draft.
    key(edit, 0x26);
    let up = text_of(edit);
    key(edit, 0x28);
    let down = text_of(edit);
    type_text(edit, "draft");
    key(edit, 0x26);
    let kept = text_of(edit);
    if up == "hello world" && down.is_empty() && kept == "draft" {
        ok("Up recalls the last request in an empty input, Down returns, a draft is never replaced");
    } else {
        fail(format!("recall: up {up:?}, down {down:?}, draft {kept:?}"));
    }

    // While Foxy works: typing still sends (an interjection), and Esc in the full chat asks to stop.
    face.send(FaceCmd::Busy(true));
    pause(200);
    send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize); // WM_SETTEXT
    type_text(edit, "also save it");
    key(edit, 0x0D);
    key(edit, 0x1B);
    let ev = events(rx, 300);
    if ev.contains(&FaceEvent::Submit("also save it".into())) && ev.contains(&FaceEvent::StopRequested) {
        ok("while busy: typed request sent, Esc in the full chat asked to stop");
    } else {
        fail(format!("while busy: events {ev:?}"));
    }
    face.send(FaceCmd::Busy(false));
    pause(200);
    key(edit, 0x1B);
    pause(300);
    if find("FoxyFacePopup").is_none() { ok("Esc when idle closed the chat") } else { fail("Esc when idle left the chat open".into()) }

    // Quick bar: a draft survives closing and reopening; the input grows to five lines, then scrolls.
    face.send(FaceCmd::ShowPopup);
    pause(400);
    let Some(bar) = find("FoxyFacePopup") else { return fail("the quick bar did not open".into()) };
    send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize);
    type_text(edit, "keep me");
    face.send(FaceCmd::HidePopup);
    pause(200);
    face.send(FaceCmd::ShowPopup);
    pause(400);
    if text_of(edit) == "keep me" { ok("the draft was kept across close and reopen") } else { fail(format!("draft after reopen: {:?}", text_of(edit))) }
    send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize);
    pause(100);
    let h1 = window_h(bar);
    let paste = |n: usize| {
        send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize);
        let text: Vec<u16> = (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\r\n").encode_utf16().chain([0]).collect();
        send_msg(edit, 0x00C2, 1, text.as_ptr() as isize); // EM_REPLACESEL (a paste)
        pause(150);
        window_h(bar)
    };
    let (h3, h5, h9) = (paste(3), paste(5), paste(9));
    run.check("09-bar-9-lines");
    let big: String = "x".repeat(50_000);
    let bigw: Vec<u16> = big.encode_utf16().chain([0]).collect();
    send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize);
    send_msg(edit, 0x00C2, 1, bigw.as_ptr() as isize);
    let pasted = text_of(edit).len();
    if h1 < h3 && h3 < h5 && h5 == h9 { ok(&format!("the bar grows with the input: {h1} → {h3} → {h5} px, capped at 5 lines ({h9})")) } else { fail(format!("input growth: {h1} {h3} {h5} {h9}")) }
    if pasted >= 2000 { ok("a 50 000-character paste is accepted") } else { fail(format!("large paste kept {pasted} characters")) }
    send_msg(edit, 0x000C, 0, w!("").as_ptr() as isize);
    type_text(edit, "from the bar");
    key(edit, 0x0D);
    let ev = events(rx, 300);
    pause(200);
    if ev.contains(&FaceEvent::Submit("from the bar".into())) && find("FoxyFacePopup").is_none() {
        ok("Enter in the quick bar sent and closed it");
    } else {
        fail(format!("quick bar Enter: events {ev:?}, still open {}", find("FoxyFacePopup").is_some()));
    }
}

// --- Control windows and a helper that takes the focus -------------------------------------------------------

static HELPER: AtomicIsize = AtomicIsize::new(0);
const WM_ACTIVATE_ME: u32 = WM_APP + 1;

unsafe extern "system" fn helper_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Never paints anything: BeginPaint/EndPaint validate, the window stays as DWM drew its frame.
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: standard empty paint cycle.
            unsafe {
                BeginPaint(h, &mut ps);
                let _ = EndPaint(h, &ps);
            }
            LRESULT(0)
        }
        // SAFETY: our own window.
        WM_ACTIVATE_ME => LRESULT(unsafe { SetForegroundWindow(h) }.as_bool() as isize),
        WM_DESTROY => {
            // SAFETY: ends this thread's loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn dwm<T>(h: HWND, attr: DWMWINDOWATTRIBUTE, v: &T) {
    // SAFETY: v is a valid value of the attribute's type.
    let _ = unsafe { DwmSetWindowAttribute(h, attr, v as *const T as *const _, size_of::<T>() as u32) };
}

/// On its own thread: the helper (a normal window that takes the focus) and three never-painted controls: A like
/// the chat (dark, rounded, acrylic), B like Settings (app window, 1-px border), C layered and never presented.
fn spawn_windows(ready: std::sync::mpsc::Sender<Vec<isize>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        // SAFETY: plain window creation and a message loop on this thread.
        unsafe {
            let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap().into();
            for name in [w!("StressHelper"), w!("StressControlA"), w!("StressControlB"), w!("StressControlC")] {
                let wc = WNDCLASSW { lpfnWndProc: Some(helper_proc), hInstance: inst, lpszClassName: name, ..Default::default() };
                RegisterClassW(&wc);
            }
            let make = |ex, cls: PCWSTR, style, x, y, w, h| {
                CreateWindowExW(ex, cls, w!("Foxy stress test"), style, x, y, w, h, None, None, Some(inst), None).unwrap()
            };
            let helper = make(Default::default(), w!("StressHelper"), WS_OVERLAPPEDWINDOW, 60, 60, 360, 200);
            let a = make(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, w!("StressControlA"), WS_POPUP, 60, 300, 560, 56);
            dwm(a, DWMWA_WINDOW_CORNER_PREFERENCE, &2i32);
            dwm(a, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL(1));
            dwm(a, DWMWA_SYSTEMBACKDROP_TYPE, &3i32);
            let b = make(WS_EX_APPWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, w!("StressControlB"), WS_POPUP, 60, 380, 460, 300);
            dwm(b, DWMWA_WINDOW_CORNER_PREFERENCE, &2i32);
            dwm(b, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL(1));
            dwm(b, DWMWA_BORDER_COLOR, &COLORREF(0x3B3E3E));
            let c = make(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("StressControlC"), WS_POPUP, 60, 700, 300, 80);
            HELPER.store(helper.0 as isize, Ordering::Relaxed);
            let _ = ready.send(vec![helper.0 as isize, a.0 as isize, b.0 as isize, c.0 as isize]);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    })
}

fn show(h: isize, cmd: SHOW_WINDOW_CMD) {
    // SAFETY: a window of this process.
    unsafe {
        let _ = ShowWindow(HWND(h as *mut _), cmd);
    }
}

fn foreground() -> HWND {
    // SAFETY: plain query.
    unsafe { GetForegroundWindow() }
}

/// Ask the helper to take the foreground (only possible while this process may set it).
fn activate_helper() -> bool {
    let h = HWND(HELPER.load(Ordering::Relaxed) as *mut _);
    // SAFETY: a window of this process; handled on its own thread.
    unsafe { SendMessageW(h, WM_ACTIVATE_ME, None, None) }.0 != 0 && foreground() == h
}

/// Tell the window it moved to a monitor at `dpi` (what Windows sends when it does): it must lay out and paint
/// again at the new size.
fn fake_dpi(class: &str, dpi: u32) {
    let Some(h) = find(class) else { return };
    let mut r = RECT::default();
    // SAFETY: a window of this process; lParam points to a RECT that outlives the synchronous call.
    unsafe {
        let _ = GetWindowRect(h, &mut r);
        let k = dpi as f64 / GetDpiForWindow(h).max(96) as f64;
        let mut s = RECT {
            left: r.left,
            top: r.top,
            right: r.left + ((r.right - r.left) as f64 * k) as i32,
            bottom: r.top + ((r.bottom - r.top) as f64 * k) as i32,
        };
        SendMessageW(h, WM_DPICHANGED, Some(WPARAM((dpi | (dpi << 16)) as usize)), Some(LPARAM(&mut s as *mut RECT as isize)));
    }
}

fn settings() -> foxy_face::Settings {
    foxy_face::Settings { theme: "dark".into(), hotkey: "Win+Shift+F".into(), voice_hotkey: "Ctrl+Alt+Space".into(), ..Default::default() }
}

/// The Settings page inside the chat, if it is on screen.
fn settings_page() -> Option<HWND> {
    let chat = find("FoxyFacePopup")?;
    // SAFETY: plain lookup of a child of our own window.
    let page = unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowExW(Some(chat), None, w!("FoxyFaceSettings"), PCWSTR::null()) }.ok()?;
    // SAFETY: plain query.
    unsafe { IsWindowVisible(page) }.as_bool().then_some(page)
}

/// Back from Settings to the conversation, as Esc on the page does.
fn settings_back() {
    if let Some(page) = settings_page() {
        key(page, 0x1B);
    }
}

/// Resize the chat to `w`×`h` pixels (what dragging an edge ends with).
fn resize(h: HWND, w: i32, hh: i32) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos};
    // SAFETY: a window of this process.
    unsafe {
        let _ = SetWindowPos(h, None, 0, 0, w, hh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// The resize border answers with the right edge codes; the middle of the conversation does not.
fn hit_edges(run: &mut Run, tag: &str, h: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{HTBOTTOM, HTBOTTOMRIGHT, HTLEFT, HTTOPLEFT, WM_NCHITTEST};
    let mut r = RECT::default();
    // SAFETY: valid out-pointer.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    let at = |x: i32, y: i32| send_msg(h, WM_NCHITTEST, 0, ((y as u16 as isize) << 16) | x as u16 as isize) as u32;
    let mid = (r.left + r.right) / 2;
    for (x, y, want, what) in [
        (r.left + 1, r.top + 1, HTTOPLEFT, "top-left corner"),
        (r.right - 2, r.bottom - 2, HTBOTTOMRIGHT, "bottom-right corner"),
        (r.left + 1, (r.top + r.bottom) / 2, HTLEFT, "left edge"),
        (mid, r.bottom - 2, HTBOTTOM, "bottom edge"),
    ] {
        let got = at(x, y);
        if got != want {
            run.failures.push(format!("{tag}: the {what} answers {got}, not {want} (no resize cursor there)"));
        }
    }
    let inside = at(mid, (r.top + r.bottom) / 2);
    if [HTLEFT, HTBOTTOM, HTBOTTOMRIGHT, HTTOPLEFT].contains(&inside) {
        run.failures.push(format!("{tag}: the middle of the chat resizes ({inside})"));
    }
}

fn close(class: &str) {
    if let Some(h) = find(class) {
        // SAFETY: a window of this process.
        unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn main() -> anyhow::Result<()> {
    // SAFETY: before any other thread exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        std::env::set_var("FOXY_THEME", "dark");
    }
    foxy_face::no_input_injection();
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let _ = std::fs::create_dir_all(&out);
    // The chat keeps its history in a file: never the user's own.
    // SAFETY: before any other thread exists.
    unsafe { std::env::set_var("FOXY_CHAT_HISTORY", format!("{out}/chat-history.txt")) };
    // Its own saved window state, never the user's (HKCU\Software\Foxy\Test\demo).
    unsafe { std::env::set_var("FOXY_INSTANCE", "demo") };
    let mut run = Run { out, failures: Vec::new(), shots: 0 };
    let (tx, rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let (wtx, wrx) = std::sync::mpsc::channel();
    let helper_thread = spawn_windows(wtx);
    let handles = wrx.recv()?;
    let t0 = Instant::now();
    let send = |c: FaceCmd| face.send(c);
    let settle = || pause(1500);

    // 0. The screen check sees empty windows: the three controls must all fail it.
    for &h in &handles[1..] {
        show(h, SW_SHOWNOACTIVATE);
    }
    pause(500);
    run.check("00-controls");
    for &h in &handles[1..] {
        show(h, SW_HIDE);
    }

    for line in ["you: open notepad and write a list", "foxy: On it. Notes at https://example.com/notes.", "· Opening Notepad", "· Typing the list", "✓ Done"] {
        send(FaceCmd::Log(line.into()));
    }

    // 1a. Foxy's pointer over the chat and over the quick bar while he works (the user's "empty frame in the
    //     middle of the screen" and "grey bar" reports): the window must step aside (hidden), never stay on
    //     screen empty, and come back painted once the pointer leaves.
    ghost_over(&mut run, &face);
    closed_windows_stay_gone(&mut run, &face);
    if std::env::args().any(|a| a == "--ghost-only") {
        send(FaceCmd::Quit);
        face.join();
        // SAFETY: windows of this process.
        unsafe {
            for &h in handles.iter().rev() {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        let _ = helper_thread.join();
        if run.failures.is_empty() {
            println!("PASS: the chat and the quick bar step aside for Foxy's pointer and come back painted");
            return Ok(());
        }
        for f in &run.failures {
            println!("FAIL {f}");
        }
        std::process::exit(1)
    }

    // 1. Rapid toggles of the quick bar and the full chat (0–40 ms apart), without and with the shield storm.
    for storm in [false, true] {
        let body = || {
            for i in 0..60u64 {
                send(match i % 5 {
                    0 | 3 => FaceCmd::ShowPopup,
                    1 => FaceCmd::ShowChat,
                    _ => FaceCmd::HidePopup,
                });
                pause(i % 4 * 13);
            }
        };
        if storm { with_shield_storm(body) } else { body() }
        settle();
        run.check(if storm { "01-toggles-shield" } else { "01-toggles" });
        send(FaceCmd::ShowChat);
        settle();
        run.check(if storm { "01-toggles-shield-chat" } else { "01-toggles-chat" });
        send(FaceCmd::HidePopup);
    }

    // 2. Busy while open (click-through switches the window's layering), toggled fast in the shield storm.
    send(FaceCmd::ShowChat);
    with_shield_storm(|| {
        for i in 0..30 {
            send(FaceCmd::Busy(i % 2 == 0));
            pause(25);
        }
    });
    send(FaceCmd::Busy(true));
    settle();
    run.check("02-chat-busy");
    send(FaceCmd::Busy(false));
    settle();
    run.check("02-chat-idle");
    send(FaceCmd::HidePopup);

    // 3. The bubble: say, unsay and say again during its 160 ms fade-in and while it types.
    send(FaceCmd::Enter { target: None });
    pause(900);
    with_shield_storm(|| {
        for i in 0..40u64 {
            let text = if i % 3 == 2 { String::new() } else { format!("Working on step {i} of the stress test.") };
            send(FaceCmd::Say(text));
            pause(i % 5 * 30);
        }
    });
    send(FaceCmd::Say("Still here, fully drawn.".into()));
    settle();
    run.check("03-bubble");
    send(FaceCmd::Say(String::new()));
    settle();
    run.check("03-bubble-gone");

    // 4. Approval cards: shown, withdrawn and queued in the shield storm, with the chat opening over them.
    with_shield_storm(|| {
        for id in 1..=12u64 {
            send(FaceCmd::Approve { id, text: format!("Stress approval #{id}: send a file?") });
            if id % 3 == 0 {
                send(FaceCmd::ShowChat);
            }
            pause(40);
            if id % 2 == 0 {
                send(FaceCmd::CancelApproval(id - 1));
                send(FaceCmd::CancelApproval(id));
            }
        }
    });
    send(FaceCmd::HidePopup);
    send(FaceCmd::Approve { id: 99, text: "Last card: allow?".into() });
    settle();
    run.check("04-card");
    for id in 1..=99 {
        send(FaceCmd::CancelApproval(id));
    }
    settle();
    run.check("04-card-gone");

    // 5. Settings (a page inside the chat) and the welcome window: open, close and reopen fast in the shield storm,
    //    then the page and the conversation swapped fast, and the chat resized with either on.
    with_shield_storm(|| {
        for i in 0..10 {
            send(FaceCmd::ShowSettings(settings()));
            pause(i * 15);
            send(FaceCmd::HidePopup);
            pause(20);
        }
        send(FaceCmd::ShowSettings(settings()));
    });
    settle();
    run.check("05-settings");
    if settings_page().is_none() {
        run.failures.push("05: Settings did not open as a page of the chat".into());
    }
    with_shield_storm(|| {
        for i in 0..12u64 {
            settings_back();
            pause(i % 4 * 15);
            send(FaceCmd::ShowSettings(settings()));
            pause(i % 3 * 20);
        }
    });
    settle();
    run.check("05-settings-toggled");
    settings_back();
    settle();
    run.check("05-settings-back");
    if settings_page().is_some() || find("FoxyFacePopup").is_none() {
        run.failures.push("05: Esc on Settings did not go back to the conversation".into());
    }
    if let Some(chat) = find("FoxyFacePopup") {
        hit_edges(&mut run, "05-resize", chat);
        let mut r = RECT::default();
        // SAFETY: valid out-pointer.
        let _ = unsafe { GetWindowRect(chat, &mut r) };
        let (w0, h0) = (r.right - r.left, r.bottom - r.top);
        for (page, sizes) in [(false, [(w0 + 220, h0 + 140), (w0 - 40, h0 - 120), (w0, h0)]), (true, [(w0 + 160, h0 - 80), (w0 - 30, h0 + 60), (w0, h0)])] {
            if page {
                send(FaceCmd::ShowSettings(settings()));
                pause(600);
            }
            with_shield_storm(|| {
                for k in 0..20 {
                    resize(chat, w0 + (k % 5) * 37 - 60, h0 + (k % 4) * 29 - 40);
                    pause(15);
                }
            });
            for (i, (w, h)) in sizes.into_iter().enumerate() {
                resize(chat, w, h);
                settle();
                run.check(&format!("05-resize-{}-{i}", if page { "settings" } else { "chat" }));
            }
            if page {
                settings_back();
            }
        }
    }
    send(FaceCmd::HidePopup);
    with_shield_storm(|| {
        for i in 0..6 {
            send(FaceCmd::ShowWelcome(settings()));
            pause(i * 20);
            close("FoxyFaceWelcome");
            pause(30);
        }
        send(FaceCmd::ShowWelcome(settings()));
    });
    settle();
    run.check("05-welcome");
    close("FoxyFaceWelcome");
    settle();
    run.check("05-closed");

    // 6. The focus moves to another window of this process: the quick bar closes, the full chat stays drawn.
    let helper = handles[0];
    show(helper, SW_SHOWNOACTIVATE);
    // Opening takes the foreground for this process (as the hotkey does); then the helper may take it.
    send(FaceCmd::ShowPopup);
    pause(500);
    let bar_had_focus = find("FoxyFacePopup").is_some_and(|b| foreground() == b);
    if activate_helper() {
        settle();
        let bar_open = find("FoxyFacePopup").is_some();
        println!("06 the bar had the foreground: {bar_had_focus}; open after the focus moved: {bar_open}");
        if bar_open {
            run.failures.push("06: the quick bar stayed open after the focus moved to another window".into());
        }
        run.check("06-bar-deactivated");
        send(FaceCmd::ShowChat);
        pause(400);
        with_shield_storm(|| {
            for _ in 0..8 {
                activate_helper();
                pause(60);
                send(FaceCmd::ShowChat);
                pause(60);
            }
        });
        activate_helper();
        settle();
        if find("FoxyFacePopup").is_none() {
            run.failures.push("06: the full chat closed when the focus moved".into());
        }
        run.check("06-chat-deactivated");
        send(FaceCmd::HidePopup);
    } else {
        println!("06 skipped: Windows does not let this process take the foreground now");
    }
    send(FaceCmd::HidePopup);
    show(helper, SW_HIDE);

    // 7. DPI changes (as when the window is dragged to a 125% or 150% monitor and back).
    send(FaceCmd::ShowChat);
    pause(500);
    for dpi in [120, 144, 96] {
        fake_dpi("FoxyFacePopup", dpi);
        settle();
        run.check(&format!("07-chat-dpi{dpi}"));
    }
    send(FaceCmd::HidePopup);
    send(FaceCmd::ShowPopup);
    pause(500);
    for dpi in [144, 96] {
        fake_dpi("FoxyFacePopup", dpi);
        settle();
        if find("FoxyFacePopup").is_none() {
            // The quick bar closes when the focus leaves it (the user clicked elsewhere meanwhile).
            println!("07 the quick bar closed at {dpi} dpi; the foreground is now another process's: {}", pid_of(foreground()) != std::process::id());
        }
        run.check(&format!("07-bar-dpi{dpi}"));
    }
    send(FaceCmd::HidePopup);
    send(FaceCmd::ShowSettings(settings()));
    pause(500);
    for dpi in [144, 96] {
        fake_dpi("FoxyFacePopup", dpi);
        settle();
        run.check(&format!("07-settings-dpi{dpi}"));
    }
    send(FaceCmd::HidePopup);

    // 9. Using the chat: select, copy, type, send, recall, Esc (messages to its own windows only, no real input).
    let saved_clip = clip_get();
    interact(&mut run, &face, &rx);
    if let Some(c) = saved_clip {
        clip_set(&c);
    }

    // 8. Everything at once, then nothing: every window must end hidden.
    with_shield_storm(|| {
        send(FaceCmd::CursorSkin(true));
        for i in 0..20u64 {
            send(FaceCmd::ShowChat);
            send(FaceCmd::Say(format!("All at once {i}")));
            send(FaceCmd::Approve { id: 200 + i, text: "Allow?".into() });
            send(FaceCmd::Busy(i % 2 == 0));
            pause(30);
            send(FaceCmd::HidePopup);
            send(FaceCmd::CancelApproval(200 + i));
        }
        send(FaceCmd::CursorSkin(false));
    });
    send(FaceCmd::Busy(false));
    send(FaceCmd::Say(String::new()));
    send(FaceCmd::Leave);
    pause(1500);
    settle();
    run.check("08-all-closed");
    let left: Vec<String> =
        ours().into_iter().filter(|w| w.class.starts_with("FoxyFace") && w.class != "FoxyFaceMain").map(|w| w.class).collect();
    if !left.is_empty() {
        run.failures.push(format!("08: still on screen after everything closed: {left:?}"));
    }

    let skipped = foxy_face::guard::SKIPPED.load(Ordering::Relaxed);
    let repairs = foxy_face::guard::REPAIRS.load(Ordering::Relaxed);
    println!("\n{} captures in {:.0}s; paints skipped and redone: {skipped}; watchdog repairs: {repairs}", run.shots, t0.elapsed().as_secs_f64());
    send(FaceCmd::Quit);
    face.join();
    // Closing the helper ends its thread (the controls go with it).
    // SAFETY: windows of this process.
    unsafe {
        for &h in handles.iter().rev() {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let _ = helper_thread.join();
    if run.failures.is_empty() {
        println!("PASS: no window was left on screen empty");
        Ok(())
    } else {
        for f in &run.failures {
            println!("FAIL {f}");
        }
        std::process::exit(1)
    }
}

/// Settings and the welcome window, opened and closed, then Foxy takes screenshots: nothing of them may stay on
/// screen (the user's "empty frame in the middle of the screen" was the size and place of the closed Settings).
fn closed_windows_stay_gone(run: &mut Run, face: &Face) {
    for (open, class, tag) in [
        (FaceCmd::ShowSettings(settings()), "FoxyFacePopup", "01b-settings"),
        (FaceCmd::ShowWelcome(settings()), "FoxyFaceWelcome", "01b-welcome"),
    ] {
        face.send(open);
        pause(1200);
        let Some(h) = find(class) else {
            run.failures.push(format!("{tag}: did not open"));
            continue;
        };
        let mut r = RECT::default();
        // SAFETY: valid out-pointer.
        let _ = unsafe { GetWindowRect(h, &mut r) };
        if class == "FoxyFacePopup" {
            face.send(FaceCmd::HidePopup);
        } else {
            close(class);
        }
        pause(800);
        let (_, _, before) = grab(r);
        for round in 0..3 {
            with_shield_storm(|| pause(800));
            pause(300);
            let (w, hh, after) = grab(r);
            save_bmp(&format!("{}/{tag}-closed-after-screenshots-{round}.bmp", run.out), w, hh, &after);
            let (b0, b1) = (outline(w, hh, &before), outline(w, hh, &after));
            println!("{tag:<26} closed, round {round}: outline score {b1:.2} (just after closing {b0:.2})");
            if b1 > 0.6 && b1 > b0 + 0.3 {
                run.failures.push(format!("{tag}: an empty frame is drawn where the closed window was (outline {b1:.2})"));
            }
        }
    }
}

/// Foxy's pointer passes over the open chat, then the quick bar, while he works.
fn ghost_over(run: &mut Run, face: &Face) {
    let visible = |class: &str| find(class).is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool());
    for (open, tag) in [(FaceCmd::ShowChat, "01a-chat"), (FaceCmd::ShowPopup, "01a-bar")] {
        face.send(open);
        pause(800);
        let Some(h) = find("FoxyFacePopup") else {
            run.failures.push(format!("{tag}: the window did not open"));
            continue;
        };
        let mut r = RECT::default();
        // SAFETY: valid out-pointer.
        let _ = unsafe { GetWindowRect(h, &mut r) };
        // The spot without the window, for the hidden check at the end.
        face.send(FaceCmd::HidePopup);
        pause(600);
        let mut baseline = Some(grab(r));
        face.send(if tag.ends_with("chat") { FaceCmd::ShowChat } else { FaceCmd::ShowPopup });
        pause(800);
        face.send(FaceCmd::Busy(true));
        pause(300);
        foxy_core::ghost::show(((r.left + r.right) / 2, (r.top + r.bottom) / 2));
        for i in 0..6 {
            pause(250);
            run.check(&format!("{tag}-pointer-over-{i}"));
        }
        // Foxy takes screenshots while he acts: each one hides his windows from the capture and shows them again.
        with_shield_storm(|| pause(1500));
        pause(300);
        run.check(&format!("{tag}-pointer-over-after-screenshots"));
        if visible("FoxyFacePopup") {
            run.failures.push(format!("{tag}: still on screen under Foxy's pointer (his click would land on it)"));
        }
        foxy_core::ghost::show((4, 4));
        with_shield_storm(|| pause(1000));
        pause(600);
        run.check(&format!("{tag}-pointer-left"));
        // The full chat comes back; the quick bar lost the keyboard when it stepped aside, so it stays closed (the
        // draft is kept) instead of reappearing without focus.
        if tag.ends_with("chat") && !visible("FoxyFacePopup") {
            run.failures.push(format!("{tag}: did not come back after Foxy's pointer left"));
        }
        foxy_core::ghost::hide();
        face.send(FaceCmd::Busy(false));
        pause(400);
        run.check(&format!("{tag}-idle"));
        face.send(FaceCmd::HidePopup);
        pause(500);
        // Screenshots taken while the window is hidden (Foxy acting with the chat closed): nothing of it may come
        // back on screen. Saved for a look, and compared with the same spot before it opened.
        with_shield_storm(|| pause(1500));
        pause(400);
        let (w, h, after) = grab(r);
        save_bmp(&format!("{}/{tag}-hidden-after-screenshots.bmp", run.out), w, h, &after);
        if let Some((_, _, before)) = baseline.take() {
            let (b0, b1) = (outline(w, h, &before), outline(w, h, &after));
            println!("{tag:<26} hidden: outline score {b1:.2} (before it opened {b0:.2})");
            if b1 > 0.6 && b1 > b0 + 0.3 {
                run.failures.push(format!("{tag}: an empty frame is drawn where the hidden window was (outline {b1:.2})"));
            }
        }
    }
}

/// How much the 1-px outline of a `w`×`h` capture looks like a drawn window frame: the share of outline pixels
/// that are a neutral grey (R≈G≈B) and differ from the pixel just inside them. A leftover DWM frame scores near
/// 1; ordinary content behind scores low.
fn outline(w: i32, h: i32, px: &[u32]) -> f64 {
    let at = |x: i32, y: i32| px[(y * w + x) as usize];
    let grey = |c: u32| {
        let (r, g, b) = ((c >> 16) & 255, (c >> 8) & 255, c & 255);
        r.abs_diff(g) < 12 && g.abs_diff(b) < 12 && (0x30..=0xA0).contains(&g)
    };
    let mut hit = 0;
    let mut all = 0;
    let mut probe = |x: i32, y: i32, ix: i32, iy: i32| {
        all += 1;
        if grey(at(x, y)) && at(x, y) != at(ix, iy) {
            hit += 1;
        }
    };
    for x in 12..w - 12 {
        probe(x, 0, x, 3);
        probe(x, h - 1, x, h - 4);
    }
    for y in 12..h - 12 {
        probe(0, y, 3, y);
        probe(w - 1, y, w - 4, y);
    }
    hit as f64 / all.max(1) as f64
}
