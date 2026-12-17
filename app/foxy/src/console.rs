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
        self.takeover.arm(on);
    }
    fn debug(&self, text: &str) {
        if std::env::var_os("FOXY_DEBUG").is_some() {
            println!("    [debug] {text}");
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
    let host = ConsoleHost { takeover: takeover.clone() };
    let out = foxy_brain::run_task(goal, &client, &mut eyes, &host, &takeover);
    takeover.arm(false);
    if !out.success && !takeover.reason().is_empty() && out.summary.starts_with("Stopped") {
        println!("  (what stopped it: {})", takeover.reason());
    }
    println!(
        "\n{} {}\n  {} steps, {} tokens, {:.1} s",
        if out.success { "Done:" } else { "Not done:" },
        out.summary,
        out.steps,
        out.tokens,
        out.seconds
    );
    Ok(if out.success { 0 } else { 1 })
}
