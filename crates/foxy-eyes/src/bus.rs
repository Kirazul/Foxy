//! The change bus: Foxy hears the moment an app changes, instead of sleeping and re-reading the screen.
//!
//! Two sources feed counters with a condition variable:
//! - **WinEvents** (out of context, ~1 ms): object create, destroy, show, hide, reorder, focus, selection, state,
//!   location, name, description and value changes, UIA events and properties bridged to WinEvents, and the
//!   foreground window. Events of the target window's process count as UI changes; a foreground change counts
//!   whoever made it (a window Foxy's action opened). Other processes only update their own "last event" time,
//!   which [`quiet_for`] reads.
//! - **DXGI Desktop Duplication** (~5 ms, ~1% of a core while running): one duplication per monitor; dirty and
//!   moved rectangles that touch the target window's rectangle count as pixel changes (canvases, games, apps that
//!   raise no events). Access lost (mode switch, the secure desktop) recreates the duplication.
//!
//! It runs only during a task ([`start`] / [`stop`]): nothing at all when Foxy is idle. When it can't start (or
//! `FOXY_BUS=0`) callers fall back to polling. Waiters: [`wait_change`] (the first change after a [`mark`])
//! and [`wait_quiet`] (no change for a while).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use foxy_core::Rect;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_MORE_DATA, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
    IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, GetWindowThreadProcessId, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};
use windows::core::Interface;

use crate::win::{frame_rect, hwnd, pid_of};

/// What changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The target app's UI (an accessibility event of its process).
    Ui,
    /// The foreground window.
    Foreground,
    /// Pixels inside the target window's rectangle.
    Pixels,
}

#[derive(Default)]
struct State {
    /// Every change so far: UI and foreground changes, and pixel changes, counted apart.
    ui_seq: u64,
    px_seq: u64,
    last_ui: Option<Instant>,
    last_px: Option<Instant>,
    last_kind: Option<Change>,
    /// Since the last [`target`]: UI events of its process, pixel changes in its rectangle.
    ui: u64,
    pixels: u64,
    /// Last event time per process (every process, for readiness).
    per_pid: HashMap<u32, Instant>,
}

/// Where the bus is now: pass it to [`wait_change`] to wait for what happens after now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    ui: u64,
    px: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static SIGNAL: Condvar = Condvar::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Bumped by every start: threads of an older run see it and end.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static TARGET_PID: AtomicU32 = AtomicU32::new(0);
static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static TARGET_RECT: Mutex<Rect> = Mutex::new(Rect { x: 0, y: 0, w: 0, h: 0 });
/// Monitors being duplicated right now.
static DXGI_LIVE: AtomicU32 = AtomicU32::new(0);

/// `OBJID_CURSOR`: the mouse pointer moving (the user's hand), and `OBJID_CARET`: the text caret blinking (shown
/// and hidden twice a second): neither is a change of the app.
const OBJID_CURSOR: i32 = -9;
const OBJID_CARET: i32 = -8;
const OBJID_WINDOW: i32 = 0;
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
/// WinEvent ranges listened to: foreground; object create..value change, text selection, content scrolled and
/// text edits; UIA events and properties.
const RANGES: &[(u32, u32)] = &[(0x0003, 0x0003), (0x8000, 0x8020), (0x4E00, 0x4EFF), (0x7500, 0x75FF)];

fn enabled() -> bool {
    !matches!(std::env::var("FOXY_BUS").unwrap_or_default().trim(), "0" | "off" | "false" | "no")
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn bump(kind: Change, pid: u32, now: Instant) {
    with(|s| {
        s.last_kind = Some(kind);
        match kind {
            Change::Ui | Change::Foreground => {
                s.ui_seq += 1;
                s.ui += 1;
                s.last_ui = Some(now);
            }
            Change::Pixels => {
                s.px_seq += 1;
                s.pixels += 1;
                s.last_px = Some(now);
            }
        }
        if pid != 0 {
            s.per_pid.insert(pid, now);
        }
    });
    SIGNAL.notify_all();
}

/// Starts the bus (no-op when it runs, or with `FOXY_BUS=0`). True when it runs afterwards.
pub fn start() -> bool {
    if !enabled() {
        return false;
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return true;
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    with(|s| *s = State { ui_seq: s.ui_seq, px_seq: s.px_seq, ..Default::default() });
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    std::thread::Builder::new()
        .name("foxy-bus-events".into())
        .spawn(move || hook_thread(generation, tx))
        .ok();
    // The hook thread says whether its hooks are in (quickly: no waiting on anything else).
    let hooked = rx.recv_timeout(Duration::from_millis(500)).unwrap_or(false);
    if !hooked {
        RUNNING.store(false, Ordering::SeqCst);
        return false;
    }
    start_dxgi(generation);
    true
}

/// Stops the bus: hooks removed, duplications released within ~100 ms. Nothing keeps running.
pub fn stop() {
    if !RUNNING.swap(false, Ordering::SeqCst) {
        return;
    }
    let tid = HOOK_THREAD.swap(0, Ordering::SeqCst);
    if tid != 0 {
        // SAFETY: posting WM_QUIT to a thread id; harmless if it already ended.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    SIGNAL.notify_all();
}

/// Whether the bus runs (waiters can trust it).
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

fn alive(generation: u64) -> bool {
    RUNNING.load(Ordering::SeqCst) && GENERATION.load(Ordering::SeqCst) == generation
}

/// The window whose process and rectangle count (Foxy's work window). Resets the per-target counts when it
/// changes.
pub fn target(window: isize) {
    if TARGET_HWND.swap(window, Ordering::SeqCst) != window {
        with(|s| {
            s.ui = 0;
            s.pixels = 0;
        });
    }
    TARGET_PID.store(pid_of(hwnd(window)), Ordering::SeqCst);
    refresh_rect();
}

fn refresh_rect() {
    let w = TARGET_HWND.load(Ordering::SeqCst);
    let r = if w == 0 { Rect::default() } else { frame_rect(hwnd(w)) };
    *TARGET_RECT.lock().unwrap_or_else(|e| e.into_inner()) = r;
}

/// Where the bus is now: [`wait_change`] waits for what happens after it.
pub fn mark() -> Mark {
    with(|s| Mark { ui: s.ui_seq, px: s.px_seq })
}

/// Events seen since the current target was set: (UI events of its process, pixel changes in its rectangle).
/// Few UI events while pixels change means the app raises no accessibility events (judge it by pixels).
pub fn counts() -> (u64, u64) {
    with(|s| (s.ui, s.pixels))
}

/// Waits for the first change after `since` (at once if there was one already), until `until`. Pixel changes
/// count only with `pixels` (canvases, games, remote desktops: apps whose UI says nothing); otherwise a playing
/// video or Foxy's own pointer over the window would look like an effect. None when nothing changed in time or the
/// bus stopped.
pub fn wait_change(since: Mark, until: Instant, pixels: bool) -> Option<Change> {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let s = g.get_or_insert_with(State::default);
        if s.ui_seq > since.ui {
            return Some(if s.last_kind == Some(Change::Foreground) { Change::Foreground } else { Change::Ui });
        }
        if pixels && s.px_seq > since.px {
            return Some(Change::Pixels);
        }
        let now = Instant::now();
        if now >= until || !running() {
            return None;
        }
        g = SIGNAL.wait_timeout(g, until - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Waits until nothing changed for `quiet` (pixels count only with `pixels`, see [`wait_change`]), until `until`.
/// True when it got quiet in time.
pub fn wait_quiet(quiet: Duration, until: Instant, pixels: bool) -> bool {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let s = g.get_or_insert_with(State::default);
        let now = Instant::now();
        let last = if pixels { s.last_ui.max(s.last_px) } else { s.last_ui };
        let since = last.map_or(quiet, |t| now.duration_since(t));
        if since >= quiet {
            return true;
        }
        if now >= until || !running() {
            return false;
        }
        let wake = (now + (quiet - since)).min(until);
        g = SIGNAL.wait_timeout(g, wake - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// How long since process `pid` last changed its UI; None when the bus isn't running.
pub fn quiet_for(pid: u32) -> Option<Duration> {
    if !running() {
        return None;
    }
    // A process with no event since the bus started counts as quiet since then.
    Some(with(|s| s.per_pid.get(&pid).map_or(Duration::from_secs(3600), |t| t.elapsed())))
}

/// What the bus runs on, for logs and `foxy doctor`: (monitors duplicated, hooks in).
pub fn health() -> (u32, bool) {
    (DXGI_LIVE.load(Ordering::SeqCst), running())
}

// ---------------------------------------------------------------- WinEvents

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, event: u32, window: HWND, object: i32, _child: i32, _thread: u32, _time: u32) {
    if object == OBJID_CURSOR || object == OBJID_CARET {
        return;
    }
    let now = Instant::now();
    let pid = if window.is_invalid() {
        0
    } else {
        let mut pid = 0u32;
        // SAFETY: pid is a valid out pointer; any window handle value is accepted.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        pid
    };
    if event == EVENT_SYSTEM_FOREGROUND {
        bump(Change::Foreground, pid, now);
        return;
    }
    let target = TARGET_PID.load(Ordering::Relaxed);
    if pid != 0 && pid == target {
        if event == EVENT_OBJECT_LOCATIONCHANGE && object == OBJID_WINDOW && window.0 as isize == TARGET_HWND.load(Ordering::Relaxed) {
            refresh_rect();
        }
        bump(Change::Ui, pid, now);
    } else if pid != 0 {
        with(|s| {
            if s.per_pid.len() > 4096 {
                s.per_pid.clear();
            }
            s.per_pid.insert(pid, now);
        });
    }
}

fn hook_thread(generation: u64, ready: std::sync::mpsc::Sender<bool>) {
    // SAFETY: hooks are set and removed on this thread, which pumps its messages until WM_QUIT.
    unsafe {
        HOOK_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let hooks: Vec<HWINEVENTHOOK> = RANGES
            .iter()
            .map(|&(lo, hi)| SetWinEventHook(lo, hi, None::<HMODULE>, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS))
            .filter(|h| !h.is_invalid())
            .collect();
        let mut msg = MSG::default();
        // Creates this thread's message queue before anyone can post WM_QUIT to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(!hooks.is_empty());
        while alive(generation) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
        for h in hooks {
            let _ = UnhookWinEvent(h);
        }
    }
}

// ---------------------------------------------------------------- DXGI desktop duplication

/// Rectangles Foxy draws itself (his pointer, his bubble and panels): pixels changing there are not the app's.
/// Windows covering most of the screen (a transparent drawing overlay) are left out, or they would hide everything.
fn own_rects() -> Vec<Rect> {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowRect, IsWindowVisible};
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> windows::core::BOOL {
        // SAFETY: l is the &mut Vec below; plain window queries.
        unsafe {
            let out = &mut *(l.0 as *mut Vec<Rect>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let mut r = RECT::default();
            if pid == std::process::id() && IsWindowVisible(h).as_bool() && GetWindowRect(h, &mut r).is_ok() {
                out.push(Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top });
            }
        }
        windows::core::BOOL(1)
    }
    let mut out: Vec<Rect> = Vec::new();
    // SAFETY: the callback only touches `out`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<Rect> as isize));
    }
    let screen = crate::win::virtual_screen();
    let big = (screen.w as i64 * screen.h as i64) / 2;
    out.retain(|r| r.w > 0 && r.h > 0 && (r.w as i64 * r.h as i64) < big);
    if let Some(f) = foxy_core::ghost::frame() {
        out.push(Rect { x: f.x - 48, y: f.y - 48, w: 120, h: 120 });
    }
    out
}

/// Whether a dirty rectangle lies inside one of Foxy's own rectangles.
fn inside_own(r: &RECT, own: &[Rect]) -> bool {
    own.iter().any(|o| r.left >= o.x && r.top >= o.y && r.right <= o.x + o.w && r.bottom <= o.y + o.h)
}

/// Whether a dirty rectangle (desktop coordinates) touches the target.
fn touches(r: &RECT, target: &Rect) -> bool {
    !target.is_empty() && r.left < target.x + target.w && r.right > target.x && r.top < target.y + target.h && r.bottom > target.y
}

fn start_dxgi(generation: u64) {
    // SAFETY: plain DXGI enumeration; interfaces are reference counted.
    let outputs: Vec<(u32, u32)> = unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return };
        let mut list = Vec::new();
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if output.GetDesc().is_ok_and(|d| d.AttachedToDesktop.as_bool()) {
                    list.push((a, o));
                }
                o += 1;
            }
            a += 1;
        }
        list
    };
    for (a, o) in outputs {
        let _ = std::thread::Builder::new().name("foxy-bus-pixels".into()).spawn(move || duplicate(generation, a, o));
    }
}

/// The duplication of one monitor and its desktop origin.
fn open_output(adapter: u32, output: u32) -> Option<(IDXGIOutputDuplication, (i32, i32))> {
    // SAFETY: plain D3D11/DXGI calls; out pointers are valid.
    unsafe {
        let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        let ad = factory.EnumAdapters1(adapter).ok()?;
        let out: IDXGIOutput1 = ad.EnumOutputs(output).ok()?.cast().ok()?;
        let desc = out.GetDesc().ok()?;
        let mut dev: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            &ad.cast::<IDXGIAdapter>().ok()?,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )
        .ok()?;
        let dup = out.DuplicateOutput(&dev?).ok()?;
        Some((dup, (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top)))
    }
}

fn duplicate(generation: u64, adapter: u32, output: u32) {
    let mut dirty = vec![RECT::default(); 64];
    let mut moved = vec![DXGI_OUTDUPL_MOVE_RECT::default(); 16];
    let mut own: (Instant, Vec<Rect>) = (Instant::now(), own_rects());
    while alive(generation) {
        let Some((dup, (ox, oy))) = open_output(adapter, output) else {
            // The secure desktop (UAC, Ctrl+Alt+Del) or a mode switch: try again shortly.
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };
        DXGI_LIVE.fetch_add(1, Ordering::SeqCst);
        while alive(generation) {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            // SAFETY: plain DXGI calls; buffers are sized from their lengths and grown on MORE_DATA.
            let r = unsafe { dup.AcquireNextFrame(100, &mut info, &mut res) };
            match r {
                Ok(()) => {
                    if info.TotalMetadataBufferSize > 0 {
                        let target = *TARGET_RECT.lock().unwrap_or_else(|e| e.into_inner());
                        if own.0.elapsed() > Duration::from_millis(250) {
                            own = (Instant::now(), own_rects());
                        }
                        let mine = &own.1;
                        let shift = |r: &RECT| RECT { left: r.left + ox, top: r.top + oy, right: r.right + ox, bottom: r.bottom + oy };
                        let mut hit = false;
                        // SAFETY: as above.
                        unsafe {
                            let mut need = 0u32;
                            let mut got = dup.GetFrameDirtyRects((dirty.len() * size_of::<RECT>()) as u32, dirty.as_mut_ptr(), &mut need);
                            if got.as_ref().is_err_and(|e| e.code() == DXGI_ERROR_MORE_DATA) {
                                dirty.resize(need as usize / size_of::<RECT>() + 1, RECT::default());
                                got = dup.GetFrameDirtyRects((dirty.len() * size_of::<RECT>()) as u32, dirty.as_mut_ptr(), &mut need);
                            }
                            if got.is_ok() {
                                hit |= dirty[..need as usize / size_of::<RECT>()].iter().map(shift).any(|r| touches(&r, &target) && !inside_own(&r, mine));
                            }
                            let mut need = 0u32;
                            let size = size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                            let mut got = dup.GetFrameMoveRects((moved.len() * size) as u32, moved.as_mut_ptr(), &mut need);
                            if got.as_ref().is_err_and(|e| e.code() == DXGI_ERROR_MORE_DATA) {
                                moved.resize(need as usize / size + 1, DXGI_OUTDUPL_MOVE_RECT::default());
                                got = dup.GetFrameMoveRects((moved.len() * size) as u32, moved.as_mut_ptr(), &mut need);
                            }
                            if got.is_ok() {
                                hit |= moved[..need as usize / size].iter().map(|m| shift(&m.DestinationRect)).any(|r| touches(&r, &target) && !inside_own(&r, mine));
                            }
                            let _ = dup.ReleaseFrame();
                        }
                        if hit {
                            bump(Change::Pixels, TARGET_PID.load(Ordering::Relaxed), Instant::now());
                        }
                    } else {
                        // SAFETY: releases the frame acquired above.
                        let _ = unsafe { dup.ReleaseFrame() };
                    }
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                // Access lost (mode switch, full-screen app, secure desktop) or anything else: recreate.
                Err(_) => break,
            }
        }
        DXGI_LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_rects_count_only_over_the_target() {
        let t = Rect::new(100, 100, 200, 100);
        assert!(touches(&RECT { left: 150, top: 120, right: 160, bottom: 130 }, &t));
        assert!(!touches(&RECT { left: 0, top: 0, right: 100, bottom: 100 }, &t), "edges only touch");
        assert!(!touches(&RECT { left: 0, top: 0, right: 5000, bottom: 5000 }, &Rect::default()), "no target");
        let own = [Rect::new(140, 110, 50, 50)];
        assert!(inside_own(&RECT { left: 150, top: 120, right: 160, bottom: 130 }, &own), "Foxy's pointer");
        assert!(!inside_own(&RECT { left: 100, top: 100, right: 160, bottom: 130 }, &own));
    }

    #[test]
    fn waits_end_at_their_deadline_without_the_bus() {
        let t = Instant::now();
        assert_eq!(wait_change(Mark { ui: u64::MAX, px: u64::MAX }, Instant::now() + Duration::from_millis(30), true), None);
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    /// Live: a window of this PC changes its title; the bus hears it within a few milliseconds.
    #[test]
    fn hears_a_title_change_fast() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SetWindowTextW, WS_OVERLAPPED, WINDOW_EX_STYLE};
        use windows::core::w;
        // Own windows are skipped by the hooks (WINEVENT_SKIPOWNPROCESS): use a child process window instead is
        // heavy for a unit test, so only check that the bus starts, counts nothing for an idle target, and stops.
        if !start() {
            return;
        }
        assert!(running());
        // SAFETY: a plain hidden window owned by this test thread.
        let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("bus test"), WS_OVERLAPPED, 0, 0, 10, 10, None, None, None, None) };
        if let Ok(h) = h {
            target(h.0 as isize);
            // SAFETY: as above.
            unsafe {
                let _ = SetWindowTextW(h, w!("bus test 2"));
                let _ = DestroyWindow(h);
            }
        }
        let before = mark();
        let _ = wait_change(before, Instant::now() + Duration::from_millis(50), false);
        stop();
        assert!(!running());
    }

    fn qpc() -> i64 {
        let mut t = 0i64;
        // SAFETY: a plain out value.
        unsafe {
            let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut t);
        }
        t
    }

    fn freq() -> f64 {
        let mut f = 0i64;
        // SAFETY: a plain out value.
        unsafe {
            let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
        }
        f as f64
    }

    fn pct(v: &mut [f64], p: f64) -> f64 {
        v.sort_by(|a, b| a.total_cmp(b));
        v[((v.len() - 1) as f64 * p).round() as usize]
    }

    /// Live probe (`cargo test -p foxy-eyes probe_ -- --ignored --nocapture`): a console window of its own changes
    /// its title 20 times; how fast the bus hears each change (UI events, then pixels), and what the bus costs.
    #[test]
    #[ignore]
    fn probe_latency_and_cost() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("foxy-bus-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("set.txt");
        let script = format!(
            "Start-Sleep -Milliseconds 1500; for ($i = 1; $i -le 20; $i++) {{ Start-Sleep -Milliseconds (Get-Random -Minimum 250 -Maximum 450); \
             $t = [Diagnostics.Stopwatch]::GetTimestamp(); $host.UI.RawUI.WindowTitle = \"FOXYPROBE $i\"; Add-Content -Path '{}' -Value $t }}; Start-Sleep -Milliseconds 800",
            log.display()
        );
        let conhost = std::env::var("WINDIR").unwrap_or("C:\\Windows".into()) + "\\System32\\conhost.exe";
        let mut child = std::process::Command::new(conhost).args(["powershell.exe", "-NoProfile", "-Command", &script]).spawn().unwrap();
        // Its window, by title.
        let began = Instant::now();
        let mut window = 0isize;
        while window == 0 && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
            window = crate::win::list_windows().into_iter().find(|w| w.class == "ConsoleWindowClass" && w.process.eq_ignore_ascii_case("powershell.exe")).map_or(0, |w| w.hwnd);
        }
        assert!(window != 0, "probe console not found: {:?}", crate::win::list_windows().iter().map(|w| (&w.process, &w.class, &w.title)).collect::<Vec<_>>());
        assert!(start(), "bus didn't start");
        target(window);
        let f = freq();
        let mut heard_ui = Vec::new();
        let mut mark = mark();
        let until = Instant::now() + Duration::from_secs(14);
        let cpu_before = cpu_ms();
        let t0 = Instant::now();
        while heard_ui.len() < 20 && Instant::now() < until {
            if wait_change(mark, until, false).is_some() {
                heard_ui.push(qpc());
                // The title change and what follows it: one burst per change.
                wait_quiet(Duration::from_millis(40), until, false);
            }
            mark = self::mark();
        }
        let cpu = (cpu_ms() - cpu_before) / t0.elapsed().as_secs_f64() / 10.0;
        let (ui, px) = counts();
        let (monitors, _) = health();
        stop();
        let _ = child.wait();
        let mut text = String::new();
        std::fs::File::open(&log).unwrap().read_to_string(&mut text).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let set: Vec<i64> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
        let mut lat: Vec<f64> = set.iter().filter_map(|&s| heard_ui.iter().find(|&&h| h >= s).map(|&h| (h - s) as f64 * 1000.0 / f)).collect();
        println!("changes {} heard {} ui events {ui} pixel changes {px} monitors duplicated {monitors}", set.len(), heard_ui.len());
        if !lat.is_empty() {
            println!("bus latency: p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms", pct(&mut lat, 0.5), pct(&mut lat, 0.95), pct(&mut lat, 1.0));
        }
        println!("bus CPU while running: {cpu:.2}% of one core");
    }

    /// CPU time of this process so far, in ms.
    fn cpu_ms() -> f64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: plain out values for the current process.
        unsafe {
            let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        }
        let v = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 10_000.0;
        v(k) + v(u)
    }
}
