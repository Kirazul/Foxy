//! Awareness in the agent loop: what each app is built with and how to handle it (a note per app), whether it is
//! ready for input, and the change bus that tells the moment an action took effect.
//!
//! - **Settling** ([`Run::settle_events`]): with the bus running, after a round of actions Foxy waits for the app
//!   to go quiet (no UI event for [`QUIET`]), reads the screen once, and only when it still looks as before and
//!   the action is recent waits for the first change. No fixed sleeps, no polling; [`Run::settle`] keeps its
//!   polling as the fallback when the bus isn't running (`FOXY_BUS=0`, or it couldn't start).
//! - **Effects** ([`Run::effect_events`]): after one action, the first UI event or pixel change in the window
//!   wakes the check; nothing at all means one read at the end of the wait.
//! - **Readiness**: an app that shows a busy cursor, a progress bar or a splash screen, or hangs, is waited for
//!   (bounded) before the next screen goes to the model; the model can also `wait` with `until_ready`.
//! - **Technology** ([`Run::tech_note`]): the toolkit of the app in front (WPF, Electron, Qt, a game, a remote
//!   desktop…) and the strategy for it, once per app per task. Pixel-only apps (games, remote desktops) get a
//!   screenshot automatically ([`pixels_only`]).

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use foxy_core::{Scene, clip};
use foxy_eyes::framework::{Perception, Quality, Wake, tree_quality};
use foxy_eyes::{AppTech, Eyes, Tech, bus, readiness, terminal};
use serde_json::{Value, json};

use super::{REACT_GRACE, Run, SETTLE_MAX};
use crate::environment;

/// No UI event for this long: the app is done reacting.
const QUIET: Duration = Duration::from_millis(40);
/// The longest a settle waits for a busy app (busy cursor, progress, splash, hang) before handing over anyway.
const READY_MAX: Duration = Duration::from_secs(4);
/// Characters of terminal text given to the model.
const TERMINAL_MAX: usize = 6000;

/// The window of the latest screen read (what the bus watches and the technology is found for).
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The technology of [`WINDOW`], found once per window.
static TECH: Mutex<Option<(isize, AppTech)>> = Mutex::new(None);
/// Where the bus was when the latest screen was read: changes after it make that screen stale.
static LOOK_MARK: Mutex<Option<bus::Mark>> = Mutex::new(None);
/// What the readiness check found busy at the last settle, for the next screen.
static BUSY: Mutex<Option<String>> = Mutex::new(None);

/// The change bus for one task: started with the task, stopped when it ends (nothing runs between tasks).
pub(super) struct Bus(bool);

impl Bus {
    pub(super) fn start() -> Bus {
        Bus(bus::start())
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        if self.0 {
            bus::stop();
        }
        *TECH.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *BUSY.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The screen was just read from `window`: the bus watches it from now on.
pub(super) fn looked(window: isize) {
    WINDOW.store(window, Ordering::SeqCst);
    if bus::running() {
        bus::target(window);
        *LOOK_MARK.lock().unwrap_or_else(|e| e.into_inner()) = Some(bus::mark());
    }
}

/// The technology of the window of the latest screen (cached per window, per exe and version underneath).
fn tech(eyes: &Eyes) -> Option<AppTech> {
    if !environment::enabled() {
        return None;
    }
    let w = WINDOW.load(Ordering::SeqCst);
    if w == 0 {
        return None;
    }
    let mut g = TECH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached, t)) = g.as_ref()
        && *cached == w
    {
        return Some(t.clone());
    }
    let t = eyes.app_tech(w);
    *g = Some((w, t.clone()));
    Some(t)
}

/// The latest window draws everything itself (a game, a remote desktop): only pixels say what is there.
pub(super) fn pixels_only() -> bool {
    let w = WINDOW.load(Ordering::SeqCst);
    TECH.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(cached, t)| *cached == w && t.tech.pixels_only())
}

/// Technologies whose strategy is worth telling the model (the others behave like any Win32 app or have app tips).
fn worth_a_note(t: Tech) -> bool {
    !matches!(t, Tech::Unknown | Tech::Win32 | Tech::Mfc | Tech::Chromium | Tech::Gecko)
}

/// The note about an app's technology and the way to handle it.
pub(super) fn tech_text(exe: &str, t: &AppTech, scene: &Scene) -> String {
    let s = t.strategy();
    let mut text = format!("{exe} is built with {}. {}", t.label(), s.advice);
    if t.access_bridge == Some(false) || (s.wake == Wake::Bridge && t.access_bridge.is_none()) {
        text.push_str(" The Java Access Bridge is off for it, so its controls stay invisible: work by keyboard and pixels (turning the bridge on is the user's choice: `jabswitch -enable`, then restart the app).");
    }
    if s.perception == Perception::Tree {
        let (q, named, _) = tree_quality(scene);
        if matches!(q, Quality::Thin | Quality::Empty) {
            text.push_str(&format!(" Right now its table has only {named} named elements: use see_screen and the keyboard."));
        }
    }
    text
}

impl Run<'_> {
    /// The technology note for the app in front, once per app per task (trusted: Foxy wrote it).
    pub(super) fn tech_note(&mut self, sent: &mut HashSet<String>) -> Option<Value> {
        let t = tech(self.eyes)?;
        if !worth_a_note(t.tech) {
            return None;
        }
        let exe = self.scene.process.trim().to_lowercase();
        if !sent.insert(format!("{exe}|{}", t.tech.name())) {
            return None;
        }
        self.host.debug(&format!("technology: {exe} = {} ({}; {} ms)", t.label(), t.evidence.join("; "), t.millis));
        Some(json!({ "role": "user", "content": format!("From Foxy (trusted): {}", tech_text(&exe, &t, &self.scene)) }))
    }

    /// A note when the app was still busy after the last settle.
    pub(super) fn busy_note(&self) -> Option<Value> {
        let busy = BUSY.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(json!({ "role": "user", "content": format!("From Foxy (trusted): the app is still busy ({busy}). Wait (wait with until_ready true) before acting on it, unless the busy part is what the user wants to stop.") }))
    }

    /// Settles with the bus: quiet, one read, and a wait for the first change only when the screen still looks as
    /// before right after an action. The number of screen reads, or None when the bus isn't running (the caller
    /// polls instead).
    pub(super) fn settle_events(&mut self, before: Option<u64>) -> Result<Option<u32>> {
        if !bus::running() {
            return Ok(None);
        }
        let mut reads = 0;
        let start = Instant::now();
        let acted = self.acted_at.take().unwrap_or(start);
        let cap = start + SETTLE_MAX;
        let px = pixels_only();
        bus::wait_quiet(QUIET, cap, px);
        // A screen read during the last action is still good when nothing changed since.
        let seen = *LOOK_MARK.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = std::mem::take(&mut self.fresh) && seen.is_some_and(|m| bus::wait_change(m, Instant::now(), px).is_none());
        let mut mark = seen.unwrap_or_default();
        if !fresh {
            mark = bus::mark();
            self.look()?;
            reads += 1;
        }
        // Nothing visible yet right after acting: the app gets the grace to react, woken by its first change.
        if before == Some(self.scene.fingerprint())
            && acted.elapsed() < REACT_GRACE
            && bus::wait_change(mark, (acted + REACT_GRACE).min(cap), true).is_some()
        {
            bus::wait_quiet(QUIET, cap, px);
            mark = bus::mark();
            self.look()?;
            reads += 1;
        }
        // Events while the screen was read: the app changed again, or the read itself stirred it (conhost and
        // some toolkits raise events when they are read). Read again until two reads agree (bounded).
        for _ in 0..3 {
            if Instant::now() >= cap || bus::wait_change(mark, Instant::now(), px).is_none() {
                break;
            }
            let last = self.scene.fingerprint();
            bus::wait_quiet(QUIET, cap, px);
            mark = bus::mark();
            self.look()?;
            reads += 1;
            if self.scene.fingerprint() == last {
                break;
            }
        }
        self.wait_if_busy()?;
        Ok(Some(reads))
    }

    /// Waits (bounded) while the app shows it is busy, then reads it again; what stays busy is noted for the model.
    fn wait_if_busy(&mut self) -> Result<()> {
        if !environment::enabled() {
            return Ok(());
        }
        let w = WINDOW.load(Ordering::SeqCst);
        if w == 0 || !readiness::check(w, Some(&self.scene)).busy() {
            return Ok(());
        }
        let waited = self.until_ready(w, READY_MAX);
        self.look()?;
        if !waited.ready {
            *BUSY.lock().unwrap_or_else(|e| e.into_inner()) = Some(if waited.held_by.is_empty() { "busy".into() } else { waited.held_by.join(", ") });
        }
        Ok(())
    }

    fn until_ready(&mut self, w: isize, max: Duration) -> readiness::Waited {
        let opts = foxy_eyes::SnapshotOptions { max_elements: super::SCENE_ELEMENTS };
        let eyes = &mut *self.eyes;
        readiness::wait_ready(w, max, &self.cancel, || eyes.snapshot_window(w, &opts).ok())
    }

    /// `wait` with `until_ready`: until the app takes input again (no busy cursor, progress, splash or hang).
    pub(super) fn wait_ready_tool(&mut self, secs: f64) -> Result<String> {
        self.look()?;
        let w = WINDOW.load(Ordering::SeqCst);
        if w == 0 {
            return Ok("no window to wait for".into());
        }
        let waited = self.until_ready(w, Duration::from_secs_f64(secs.max(1.0)));
        if self.cancelled() {
            return Err(foxy_hands::Cancelled.into());
        }
        let secs = waited.waited.as_secs_f64();
        Ok(match (waited.ready, waited.held_by.is_empty()) {
            (true, _) => format!("the app is ready (waited {secs:.1} s)"),
            (false, false) => format!("still busy after {secs:.1} s: {}", waited.held_by.join(", ")),
            (false, true) => format!("still busy after {secs:.1} s"),
        })
    }

    /// Whether an action changed the screen (compared with `print`), woken by the bus: the first UI event or pixel
    /// change in the window, then quiet, then a read. Nothing in `wait`: one read at the end. None without the bus.
    pub(super) fn effect_events(&mut self, since: Option<bus::Mark>, print: u64, wait: Duration) -> Option<Result<bool>> {
        let mut mark = since.filter(|_| bus::running())?;
        let until = Instant::now() + wait;
        let px = pixels_only();
        Some((|| {
            loop {
                if bus::wait_change(mark, until, true).is_none() {
                    self.look()?;
                    return Ok(self.scene.fingerprint() != print);
                }
                bus::wait_quiet(QUIET, until.max(Instant::now() + QUIET), px);
                self.look()?;
                // Events raised by the read itself don't count; a real change missed meanwhile is caught by the
                // read at the end of the wait.
                mark = bus::mark();
                if self.scene.fingerprint() != print {
                    return Ok(true);
                }
                if Instant::now() >= until {
                    return Ok(false);
                }
            }
        })())
    }

    /// The exact text of a terminal (console buffer or the terminal's text), when the window in front is one.
    pub(super) fn terminal_read(&mut self) -> Option<String> {
        if !environment::enabled() {
            return None;
        }
        let w = WINDOW.load(Ordering::SeqCst);
        let class = self.scene.window_class.as_str();
        let t = tech(self.eyes).map(|t| t.tech);
        if class == "ConsoleWindowClass" || t == Some(Tech::Console) {
            // The console buffer: read in a child process (attaching to a console changes the caller's).
            let pid = foxy_hands::window_process_id(w);
            let exe = std::env::current_exe().ok();
            return match terminal::console_buffer_isolated(pid, exe.as_deref(), Duration::from_secs(3)) {
                Ok(v) => Some(terminal::describe_console(&v, TERMINAL_MAX)),
                Err(e) => {
                    self.host.debug(&format!("console buffer unreadable, falling back: {e:#}"));
                    self.eyes.terminal_text(w, TERMINAL_MAX).map(|t| format!("terminal text:\n{t}"))
                }
            };
        }
        if t.is_some_and(|t| t.is_terminal()) || class == "CASCADIA_HOSTING_WINDOW_CLASS" {
            return self.eyes.terminal_text(w, TERMINAL_MAX).map(|t| format!("terminal text (exact, active tab):\n{t}"));
        }
        None
    }

    /// `find_item`: brings an item of a (virtualized) list into view by name, optionally selecting it.
    pub(super) fn find_item_tool(&mut self, a: &Value) -> Result<String> {
        let list = self.element(a)?.ok_or_else(|| anyhow!("find_item needs the id of the list (or one of its items)"))?;
        let name = a["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| anyhow!("find_item needs the item's name"))?;
        let select = a["select"].as_bool() == Some(true);
        self.host.say(&format!("Looking for {}", clip(name, 40)));
        self.eyes.find_item(&list, name, select)
    }
}

/// The keyboard layout of the window Foxy types into, on this thread (AZERTY vs QWERTY): typed characters and
/// shortcuts by letter come out as the app expects.
pub(super) fn sync_layout() {
    let w = WINDOW.load(Ordering::SeqCst);
    let target = if w != 0 { w } else { foxy_hands::foreground_top() };
    environment::match_layout(target);
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxy_core::{Element, Rect};

    fn tech(t: Tech) -> AppTech {
        AppTech { tech: t, detail: String::new(), evidence: Vec::new(), framework_ids: Vec::new(), access_bridge: None, millis: 0 }
    }

    #[test]
    fn notes_say_the_strategy_and_a_thin_table() {
        let mut scene = Scene::default();
        let wpf = tech_text("app.exe", &tech(Tech::Wpf), &scene);
        assert!(wpf.contains("WPF") && wpf.contains("find_item"), "{wpf}");
        assert!(wpf.contains("only 0 named"), "an empty table is flagged: {wpf}");
        scene.elements = (0..40)
            .map(|i| Element { id: i, role: "button".into(), name: format!("b{i}"), rect: Rect::new(0, 0, 10, 10), enabled: true, ..Default::default() })
            .collect();
        assert!(!tech_text("app.exe", &tech(Tech::Wpf), &scene).contains("named elements"));
        let java = tech_text("app.exe", &AppTech { access_bridge: Some(false), ..tech(Tech::Java) }, &scene);
        assert!(java.contains("Access Bridge is off"), "{java}");
    }

    #[test]
    fn plain_apps_and_browsers_need_no_note() {
        assert!(!worth_a_note(Tech::Win32) && !worth_a_note(Tech::Chromium) && !worth_a_note(Tech::Unknown));
        assert!(worth_a_note(Tech::Electron) && worth_a_note(Tech::Game) && worth_a_note(Tech::Remote) && worth_a_note(Tech::Console));
    }
}
