//! Is the app ready for input? Foxy never acts on an app that is still loading and never waits blindly.
//!
//! [`check`] reads every signal at once in well under a millisecond (no snapshot): the window is not responding
//! (`IsHungAppWindow`), disabled behind a modal dialog, shows the busy or app-starting cursor, is a splash screen,
//! shows a running progress bar (from the scene), its UI is still changing (the change bus's events), and its
//! process's CPU and disk/network I/O since the last check (a hint). [`wait_ready`] waits on those signals, driven
//! by the change bus's events when it runs, up to a limit, and says what it waited for.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use foxy_core::Scene;
use windows::Win32::Foundation::{CloseHandle, FILETIME, POINT};
use windows::Win32::System::Threading::{
    GetProcessIoCounters, GetProcessTimes, IO_COUNTERS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, GW_ENABLEDPOPUP, GWL_STYLE, GetCursorInfo, GetWindow, GetWindowLongPtrW, IDC_APPSTARTING, IDC_WAIT,
    IsHungAppWindow, IsWindow, LoadCursorW, WS_CAPTION, WS_POPUP, WS_THICKFRAME,
};

use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

use crate::bus;
use crate::win::{frame_rect, hwnd, pid_of, virtual_screen};

/// The UI counts as still changing for this long after its last event.
pub const QUIET: Duration = Duration::from_millis(80);
/// CPU above this share of one core while the UI is changing means "working".
const BUSY_CPU: f32 = 0.6;

/// What the signals say about one window right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Readiness {
    /// "Not responding".
    pub hung: bool,
    /// Disabled behind a modal dialog of its own (the dialog needs an answer first).
    pub modal: bool,
    /// The hourglass is over the window.
    pub wait_cursor: bool,
    /// The app-starting cursor (arrow with hourglass) is showing: something is launching.
    pub starting: bool,
    /// The window looks like a splash screen (no caption, a popup): the main window is still coming.
    pub splash: bool,
    /// A progress bar in the window short of its end, in percent.
    pub progress: Option<f64>,
    /// Milliseconds since the window's process last changed its UI (None: the change bus isn't running).
    pub quiet_ms: Option<u64>,
    /// The process's CPU since the last check, in cores (1.0 = one core fully busy).
    pub cpu: Option<f32>,
    /// The process's I/O (disk and network) since the last check, in KB/s.
    pub io_kbps: Option<f32>,
}

impl Readiness {
    /// Something says "not yet" (a modal dialog is not "busy": it waits for an answer).
    pub fn busy(&self) -> bool {
        self.hung
            || self.wait_cursor
            || self.splash
            || self.progress.is_some()
            || self.quiet_ms.is_some_and(|q| q < QUIET.as_millis() as u64 && self.cpu.is_some_and(|c| c >= BUSY_CPU))
    }

    /// The signals in words, for the model; None when nothing is worth saying.
    pub fn describe(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.hung {
            parts.push("not responding".into());
        }
        if self.modal {
            parts.push("a dialog of this app is open and waits for an answer".into());
        }
        if self.splash {
            parts.push("showing a splash screen (the main window is still coming)".into());
        }
        if let Some(p) = self.progress {
            parts.push(format!("a progress bar is at {p:.0}%"));
        }
        if self.wait_cursor {
            parts.push("busy cursor".into());
        } else if self.starting {
            parts.push("an app is starting".into());
        }
        if self.busy() && self.cpu.is_some_and(|c| c >= BUSY_CPU) {
            parts.push(format!("working ({:.0}% CPU)", self.cpu.unwrap_or(0.0) * 100.0));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

/// The running part of the first progress bar in `scene` that is short of its end (percent).
pub fn running_progress(scene: &Scene) -> Option<f64> {
    scene.elements.iter().filter(|e| e.role == "progressbar" && !e.hidden && e.enabled).find_map(|e| {
        let l = e.level?;
        let span = l.max - l.min;
        let pct = (l.value - l.min) / span * 100.0;
        // An indeterminate bar reports 0; an empty or full one is not a running task.
        (span > 0.0 && pct > 0.5 && pct < 99.5).then_some(pct)
    })
}

/// A fixed-size popup without a caption that isn't full screen: how splash screens look (frameless app windows
/// can be resized, splash screens can't).
fn looks_like_splash(style: u32, w: i32, h: i32, screen: (i32, i32)) -> bool {
    style & WS_POPUP.0 != 0
        && style & WS_CAPTION.0 != WS_CAPTION.0
        && style & WS_THICKFRAME.0 == 0
        && w > 120
        && h > 80
        && w < screen.0 * 3 / 4
        && h < screen.1 * 3 / 4
}

/// Cumulative CPU (100 ns units) and I/O bytes of a process.
fn process_counters(pid: u32) -> Option<(u64, u64)> {
    // SAFETY: the handle is closed before returning; out pointers are valid.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let t = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok();
        let mut io = IO_COUNTERS::default();
        let i = GetProcessIoCounters(h, &mut io).ok();
        let _ = CloseHandle(h);
        let ft = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        t?;
        let bytes = i.map_or(0, |_| io.ReadTransferCount + io.WriteTransferCount + io.OtherTransferCount);
        Some((ft(k) + ft(u), bytes))
    }
}

/// The last counters read per process, for rates between two checks.
/// Per process: when it was sampled, its CPU time (100 ns units) and bytes read and written.
type Sample = (Instant, u64, u64);
static SAMPLES: Mutex<Option<HashMap<u32, Sample>>> = Mutex::new(None);

/// CPU (cores) and I/O (KB/s) of a process since its last sample (at least 30 ms ago); None the first time.
fn rates(pid: u32) -> (Option<f32>, Option<f32>) {
    let Some((cpu, io)) = process_counters(pid) else { return (None, None) };
    let now = Instant::now();
    let Ok(mut map) = SAMPLES.lock() else { return (None, None) };
    let map = map.get_or_insert_with(HashMap::new);
    let out = match map.get(&pid) {
        Some(&(at, c0, io0)) if now.duration_since(at) >= Duration::from_millis(30) && now.duration_since(at) < Duration::from_secs(5) => {
            let secs = now.duration_since(at).as_secs_f32();
            (Some((cpu.saturating_sub(c0)) as f32 / 1e7 / secs), Some(io.saturating_sub(io0) as f32 / 1024.0 / secs))
        }
        Some(&(at, ..)) if now.duration_since(at) < Duration::from_millis(30) => return (None, None),
        _ => (None, None),
    };
    if map.len() > 256 {
        map.clear();
    }
    map.insert(pid, (now, cpu, io));
    out
}

/// Every readiness signal of `window` now; `scene` (the latest snapshot of it) adds progress bars.
pub fn check(window: isize, scene: Option<&Scene>) -> Readiness {
    let h = hwnd(window);
    // SAFETY: these calls accept any window handle value.
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return Readiness::default();
    }
    let pid = pid_of(h);
    // SAFETY: as above; GetWindow only reads.
    let (hung, enabled, popup) = unsafe { (IsHungAppWindow(h).as_bool(), IsWindowEnabled(h).as_bool(), GetWindow(h, GW_ENABLEDPOPUP).ok()) };
    let modal = !enabled && popup.is_some_and(|p| !p.is_invalid() && p != h);
    let rect = frame_rect(h);
    let (wait_cursor, starting) = cursor_state(&rect);
    // SAFETY: reads the window's style.
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let screen = virtual_screen();
    // A splash screen has next to nothing to click.
    let thin = scene.is_none_or(|s| s.elements.iter().filter(|e| e.id > 0).count() < 12);
    let splash = thin && looks_like_splash(style, rect.w, rect.h, (screen.w, screen.h));
    let (cpu, io_kbps) = rates(pid);
    Readiness {
        hung,
        modal,
        wait_cursor,
        starting,
        splash,
        progress: scene.and_then(running_progress),
        quiet_ms: bus::quiet_for(pid).map(|d| d.as_millis() as u64),
        cpu,
        io_kbps,
    }
}

/// (the hourglass is over `rect`, the app-starting cursor shows anywhere).
fn cursor_state(rect: &foxy_core::Rect) -> (bool, bool) {
    let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    // SAFETY: ci is sized for the call; LoadCursorW with no instance returns the shared system cursors.
    unsafe {
        if GetCursorInfo(&mut ci).is_err() || ci.hCursor.is_invalid() {
            return (false, false);
        }
        let wait = LoadCursorW(None, IDC_WAIT).map(|c| c == ci.hCursor).unwrap_or(false);
        let start = LoadCursorW(None, IDC_APPSTARTING).map(|c| c == ci.hCursor).unwrap_or(false);
        let POINT { x, y } = ci.ptScreenPos;
        (wait && rect.contains(x, y), start)
    }
}

/// How a wait for readiness went.
#[derive(Clone, Debug)]
pub struct Waited {
    pub ready: bool,
    pub waited: Duration,
    /// The signals that held it up (in words), empty when it was ready at once.
    pub held_by: Vec<String>,
    pub last: Readiness,
}

/// Waits until `window` is ready (see [`Readiness::busy`]) or `max` passed, driven by the change bus's events when
/// it runs (else checked every 50 ms). `scene` is called to refresh progress bars, at most every 300 ms.
pub fn wait_ready(window: isize, max: Duration, cancel: &AtomicBool, mut scene: impl FnMut() -> Option<Scene>) -> Waited {
    let start = Instant::now();
    let mut held_by: Vec<String> = Vec::new();
    let mut snap = scene();
    let mut snap_at = Instant::now();
    // A bar that doesn't move between two reads is a gauge (disk usage, a level), not a task running.
    let mut last_progress: Option<f64> = None;
    let mut static_bar = false;
    loop {
        let mut r = check(window, snap.as_ref());
        if static_bar {
            r.progress = None;
        }
        if !r.busy() || start.elapsed() >= max || cancel.load(Ordering::SeqCst) {
            return Waited { ready: !r.busy(), waited: start.elapsed(), held_by, last: r };
        }
        if let Some(d) = r.describe()
            && !held_by.contains(&d)
        {
            held_by.push(d);
        }
        // Sleep until the app does something (or a short tick), never a fixed long wait.
        let tick = Instant::now() + Duration::from_millis(50);
        if bus::running() {
            let mark = bus::mark();
            let _ = bus::wait_change(mark, tick.min(start + max), false);
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
        if r.progress.is_some() && snap_at.elapsed() >= Duration::from_millis(400) {
            snap = scene();
            snap_at = Instant::now();
            let now = snap.as_ref().and_then(running_progress);
            static_bar = now.is_some() && now == last_progress.or(r.progress);
            last_progress = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxy_core::{Element, Level};

    #[test]
    fn progress_bars_short_of_their_end_are_running() {
        let mut s = Scene::default();
        let bar = |v: f64| Element { id: 1, role: "progressbar".into(), enabled: true, level: Some(Level { value: v, min: 0.0, max: 100.0 }), ..Default::default() };
        s.elements.push(bar(0.0));
        assert_eq!(running_progress(&s), None, "indeterminate or not started");
        s.elements[0] = bar(40.0);
        assert_eq!(running_progress(&s), Some(40.0));
        s.elements[0] = bar(100.0);
        assert_eq!(running_progress(&s), None, "finished");
    }

    #[test]
    fn busy_only_for_signals_that_mean_wait() {
        let calm = Readiness { quiet_ms: Some(500), cpu: Some(0.9), ..Default::default() };
        assert!(!calm.busy(), "a busy CPU with a quiet UI is a video, not loading");
        let loading = Readiness { quiet_ms: Some(10), cpu: Some(0.9), ..Default::default() };
        assert!(loading.busy());
        let modal = Readiness { modal: true, ..Default::default() };
        assert!(!modal.busy() && modal.describe().unwrap().contains("dialog"));
        let hung = Readiness { hung: true, progress: Some(30.0), ..Default::default() };
        assert_eq!(hung.describe().unwrap(), "not responding, a progress bar is at 30%");
    }

    #[test]
    fn splash_screens_are_captionless_popups() {
        let popup = WS_POPUP.0;
        assert!(looks_like_splash(popup, 600, 400, (1920, 1080)));
        assert!(!looks_like_splash(popup | WS_CAPTION.0, 600, 400, (1920, 1080)), "a normal window");
        assert!(!looks_like_splash(popup, 1920, 1080, (1920, 1080)), "full screen");
        assert!(!looks_like_splash(popup, 60, 40, (1920, 1080)), "a tooltip");
    }

    #[test]
    fn checks_this_pcs_windows_fast() {
        let Some(w) = crate::list_windows().into_iter().next() else { return };
        let t = Instant::now();
        let r = check(w.hwnd, None);
        let again = check(w.hwnd, None);
        println!("{}: {r:?} / {again:?} in {} us", w.process, t.elapsed().as_micros());
        assert!(t.elapsed() < Duration::from_millis(200));
    }
}
