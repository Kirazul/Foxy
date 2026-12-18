//! Command-line helpers: attach to the parent console, and run one task with printed progress.
//!
//! `FOXY_INTERJECT=<file>` scripts what the user says during the task, one `<seconds>\t<words>` per line (seconds
//! from the start): each line goes through the same classifier and state as in the app (stop, pause, continue,
//! steer, queue, replace, side questions), with its timing printed, so interruptions can be tried from a terminal.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use foxy_brain::interrupt::control::{Control, Effect, Gate, Source};
use foxy_brain::interrupt::{self, Ctx, Side};
use foxy_brain::{Client, Host};
use foxy_core::{Pose, Rect};
use foxy_guard::Takeover;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

/// Foxy is a GUI-subsystem exe; attach to the terminal that started it so prints show up there.
pub fn attach() {
    // SAFETY: harmless if there is no parent console or we are already attached.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Prints instead of showing Foxy. Risky actions are refused (nobody is there to approve).
struct ConsoleHost {
    takeover: Takeover,
    /// Foxy's cursor overlay, on a thread of its own, from his first action to the end of the task.
    overlay: std::sync::Mutex<Option<foxy_face::CursorOverlay>>,
    /// Holds, pauses, steering and the queue (from `FOXY_INTERJECT`).
    control: Arc<Control>,
    /// When the last steer was heard: the next model call reports how soon it came.
    steered_at: Arc<Mutex<Option<Instant>>>,
}

impl Host for ConsoleHost {
    fn say(&self, text: &str) {
        println!("  foxy: {text}");
    }
    fn pose(&self, _: Pose) {}
    fn target(&self, _: Rect) {}
    fn approve(&self, action: &str, reason: &str) -> bool {
        println!("  guard: refused \"{action}\" ({reason}); set FOXY_FULL_ACCESS=1 or run Foxy normally to approve");
        false
    }
    fn ask(&self, question: &str) -> Option<String> {
        println!("  foxy asks: {question} (no answer in command-line mode)");
        None
    }
    fn driving(&self, on: bool) {
        // With the shared cursor the watch (for a real Esc) runs from Foxy's first action to the end of the task.
        if on || !self.takeover.is_shared() {
            self.takeover.arm(on);
        }
        if on && let Ok(mut overlay) = self.overlay.lock()
            && overlay.is_none()
        {
            *overlay = foxy_face::cursor_overlay();
        }
    }
    fn paused(&self) -> bool {
        self.control.gate() != Gate::Go || self.takeover.yielded()
    }
    fn pause_why(&self) -> foxy_core::UserWait {
        use foxy_core::{ControlPhase, UserWait};
        match self.control.view().phase {
            _ if self.takeover.yielded() => UserWait::TookOver,
            ControlPhase::TookOver => UserWait::TookOver,
            ControlPhase::Paused => UserWait::Paused,
            _ => UserWait::Talking,
        }
    }
    fn interjection(&self) -> Option<String> {
        self.control.take_steer()
    }
    fn steer_pending(&self) -> bool {
        self.control.steer_pending()
    }
    fn debug(&self, text: &str) {
        if std::env::var_os("FOXY_DEBUG").is_some() {
            println!("    [debug] {text}");
        }
    }
    fn status(&self, status: &foxy_core::TaskStatus) {
        use foxy_core::TaskStatus;
        if matches!(status, TaskStatus::Thinking { .. })
            && let Some(at) = self.steered_at.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            println!("  [latency] steer → model re-asked in {} ms", at.elapsed().as_millis());
        }
        match status {
            TaskStatus::Stalled { .. } | TaskStatus::Retrying { .. } | TaskStatus::WaitingForYou { .. } => {
                println!("  [{}] {}", status.kind(), status.line())
            }
            TaskStatus::Finished { .. } => {}
            _ if std::env::var_os("FOXY_DEBUG").is_some() => println!("    [status] {} {}", status.kind(), status.line()),
            _ => {}
        }
    }
    fn result(&self, tool: &str, text: &str) {
        println!("    {tool} → {}", foxy_core::clip(&text.replace('\n', " | "), 160));
    }
}

/// `<seconds>\t<words>` lines (blank lines and `#` comments skipped).
fn script(text: &str) -> Vec<(Duration, String)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let (at, words) = l.split_once('\t')?;
            Some((Duration::from_secs_f64(at.trim().parse().ok()?), words.trim().to_string()))
        })
        .collect()
}

/// Play the interjection script against the running task: classify each line, apply its effects, print timings.
fn interjections(lines: Vec<(Duration, String)>, control: Arc<Control>, takeover: Takeover, client: Client, steered_at: Arc<Mutex<Option<Instant>>>, started: Instant, next: Arc<Mutex<Vec<String>>>) {
    std::thread::spawn(move || {
        for (at, words) in lines {
            if let Some(wait) = at.checked_sub(started.elapsed()) {
                std::thread::sleep(wait);
            }
            let heard = Instant::now();
            let (goal, awaiting) = control.with(|s| (s.goal().to_string(), s.awaiting()));
            let mut v = interrupt::classify(&words, &Ctx { goal: &goal, awaiting });
            let local = heard.elapsed();
            if !v.sure
                && matches!(v.intent, interrupt::Intent::Steer | interrupt::Intent::Queue)
                && let Some(i) = interrupt::ask_model(&client, &goal, &words, Duration::from_millis(2500))
            {
                println!("  [interject] the model sorted it: {} → {}", v.intent.name(), i.name());
                v.intent = i;
            }
            println!("  you: {words}\n  [interject] {} (sure: {}) in {} µs", v.intent.name(), v.sure, local.as_micros());
            let fx = control.with(|s| s.heard(&v, Source::Typed, Instant::now()));
            for e in fx {
                match e {
                    Effect::Abort => {
                        takeover.cancel();
                        println!("  [latency] stop → cancel sent at {} µs", heard.elapsed().as_micros());
                    }
                    Effect::Steered => {
                        *steered_at.lock().unwrap_or_else(PoisonError::into_inner) = Some(heard);
                        println!("  foxy: Got it, updating the plan…");
                    }
                    Effect::Start(x) => next.lock().unwrap_or_else(PoisonError::into_inner).push(x),
                    Effect::SideAnswer(side, q) => {
                        let local = match side {
                            Side::Time => Some(crate::app::interrupts::clock(false)),
                            Side::Date => Some(crate::app::interrupts::clock(true)),
                            _ => None,
                        };
                        match local {
                            Some(a) => println!("  foxy (aside): {a}"),
                            None => match interrupt::side_answer(&client, &goal, "", &q, &std::sync::atomic::AtomicBool::new(false)) {
                                Ok(a) => println!("  foxy (aside, {} ms): {a}", heard.elapsed().as_millis()),
                                Err(e) => println!("  foxy (aside) failed: {e:#}"),
                            },
                        }
                    }
                    Effect::GiveBack => takeover.give_back(),
                    Effect::Note(n) => println!("  [interject] {n:?}"),
                    Effect::Approve(_) | Effect::Answer(_) => {}
                }
            }
        }
    });
}

pub fn run_task(goal: &str) -> Result<i32> {
    if goal.trim().is_empty() {
        bail!("usage: foxy do \"<task>\"");
    }
    let Some(cfg) = crate::config::model() else { bail!("{}", crate::config::NO_KEY) };
    println!("Foxy: {goal}\n  model: {} at {}", cfg.model, cfg.base_url);
    let side_client = Client::new(cfg.clone());
    let client = Client::new(cfg);
    let mut eyes = foxy_eyes::Eyes::new()?;
    let takeover = Takeover::start();
    let control = Arc::new(Control::default());
    let steered_at = Arc::new(Mutex::new(None));
    let next = Arc::new(Mutex::new(Vec::new()));
    let lines = match std::env::var_os("FOXY_INTERJECT") {
        Some(path) => script(&std::fs::read_to_string(&path)?),
        None => Vec::new(),
    };
    if !lines.is_empty() {
        // With a script someone can give the PC back, so a click pauses instead of stopping.
        takeover.yield_clicks(true);
        println!("  interjections: {} scripted", lines.len());
    }
    let host = ConsoleHost { takeover: takeover.clone(), overlay: Default::default(), control: control.clone(), steered_at: steered_at.clone() };
    control.with(|s| s.start(goal));
    interjections(lines, control.clone(), takeover.clone(), side_client, steered_at, Instant::now(), next.clone());
    let out = foxy_brain::run_task(goal, &client, &mut eyes, &host, &takeover);
    let stopped = !out.success && control.view().phase == foxy_core::ControlPhase::Stopping;
    for e in control.with(|s| s.finish(stopped, Instant::now())) {
        if let Effect::Start(x) = e {
            next.lock().unwrap_or_else(PoisonError::into_inner).push(x);
        } else if let Effect::Note(n) = e {
            println!("  [interject] {n:?}");
        }
    }
    if let Ok(mut overlay) = host.overlay.lock() {
        overlay.take();
    }
    takeover.arm(false);
    if !out.success && !takeover.reason().is_empty() && out.summary.starts_with("Stopped") {
        println!("  (what stopped it: {})", takeover.reason());
    }
    println!(
        "\n{} {}\n  {} steps, {} tokens, {:.1} s, {} screenshots",
        if out.success { "Done:" } else { "Not done:" },
        out.summary,
        out.steps,
        out.tokens,
        out.seconds,
        out.screenshots
    );
    let next: Vec<String> = std::mem::take(&mut *next.lock().unwrap_or_else(PoisonError::into_inner));
    if let Some(n) = next.first() {
        println!("  next (queued or replacing): {n}");
        if std::env::var_os("FOXY_INTERJECT_RUN_NEXT").is_some() {
            takeover.reset();
            let host2 = ConsoleHost { takeover: takeover.clone(), overlay: Default::default(), control: control.clone(), steered_at: Default::default() };
            control.with(|s| s.start(n));
            let o = foxy_brain::run_task(n, &client, &mut eyes, &host2, &takeover);
            println!("\n{} {}", if o.success { "Done:" } else { "Not done:" }, o.summary);
        }
    }
    // A failed or long task is worth a short reflection now (one small model call), while nothing runs.
    let lessons = foxy_brain::learn::reflect_pending(&client, 1);
    if lessons > 0 {
        println!("  learned {lessons} lesson(s) from this task (foxy learned)");
    }
    Ok(if out.success { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interjection_scripts_read_seconds_and_words() {
        let s = script("# try it\n2\twait\n\n5.5\tcontinue\nbad line\n7\tuse Firefox instead\n");
        assert_eq!(s.len(), 3);
        assert_eq!(s[1], (Duration::from_millis(5500), "continue".to_string()));
        assert_eq!(s[2].1, "use Firefox instead");
    }
}
