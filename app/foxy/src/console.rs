//! Command-line helpers: attach to the parent console, and run one task with printed progress.

use anyhow::{Result, bail};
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
    fn debug(&self, text: &str) {
        if std::env::var_os("FOXY_DEBUG").is_some() {
            println!("    [debug] {text}");
        }
    }
    fn status(&self, status: &foxy_core::TaskStatus) {
        use foxy_core::TaskStatus;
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

pub fn run_task(goal: &str) -> Result<i32> {
    if goal.trim().is_empty() {
        bail!("usage: foxy do \"<task>\"");
    }
    let Some(cfg) = crate::config::model() else { bail!("{}", crate::config::NO_KEY) };
    println!("Foxy: {goal}\n  model: {} at {}", cfg.model, cfg.base_url);
    let client = Client::new(cfg);
    let mut eyes = foxy_eyes::Eyes::new()?;
    let takeover = Takeover::start();
    let host = ConsoleHost { takeover: takeover.clone(), overlay: Default::default() };
    let out = foxy_brain::run_task(goal, &client, &mut eyes, &host, &takeover);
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
    // A failed or long task is worth a short reflection now (one small model call), while nothing runs.
    let lessons = foxy_brain::learn::reflect_pending(&client, 1);
    if lessons > 0 {
        println!("  learned {lessons} lesson(s) from this task (foxy learned)");
    }
    Ok(if out.success { 0 } else { 1 })
}
