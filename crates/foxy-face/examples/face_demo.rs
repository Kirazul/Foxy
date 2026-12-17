//! Walks through everything the face can do. Run with:
//!
//! ```text
//! set FOXY_SHOW_IN_CAPTURE=1   (optional: lets screenshots see Foxy)
//! cargo run -p foxy-face --example face_demo            # the full tour (~50 s)
//! cargo run -p foxy-face --example face_demo -- popup   # only the popup and the approval card (~20 s)
//! cargo run -p foxy-face --example face_demo -- settings dark [base-url] [secs]   # Settings › Model with
//!                                    # made-up values (no base URL: the provider list); nothing is saved
//! cargo run -p foxy-face --example face_demo -- welcome light [secs]   # the first-run window, same way
//! set FOXY_LANGUAGE=fr   (optional: the face in another language; FOXY_SETTINGS_TAB=voice|general|
//!                         language opens Settings on that tab, the last with the language list open)
//! ```
//!
//! Each step is printed with its time so you can follow along; events from the face are printed too.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use foxy_core::{Pose, Rect};
use foxy_face::{Face, FaceCmd, FaceEvent};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

struct Demo {
    face: Face,
    rx: Receiver<FaceEvent>,
    t0: Instant,
}

impl Demo {
    fn step(&self, what: &str, cmd: FaceCmd) {
        println!("[{:5.1}s] {what}", self.t0.elapsed().as_secs_f64());
        self.face.send(cmd);
    }

    /// Wait, printing any events that arrive. Returns early with an approval answer if one comes in.
    fn wait(&self, secs: f64) -> Option<bool> {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(ev) => {
                    println!("[{:5.1}s]   event: {ev:?}", self.t0.elapsed().as_secs_f64());
                    if let FaceEvent::Approval { allow, .. } = ev {
                        return Some(allow);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide DPI awareness, set before any window exists, so screen sizes are physical pixels.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // Never leave the orange cursor behind, even on a panic.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        foxy_face::restore_system_cursors();
        hook(info);
    }));

    // The interface language, from this process's FOXY_LANGUAGE (like the app): the Windows language when unset.
    foxy_core::i18n::set(foxy_core::i18n::from_setting(std::env::var("FOXY_LANGUAGE").ok().as_deref()));
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("settings" | "welcome")) {
        return windows_only(&args);
    }
    let popup_only = std::env::args().any(|a| a == "popup");
    let (tx, rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let demo = Demo { face: face.clone(), rx, t0: Instant::now() };
    // SAFETY: plain queries.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let at = |fx: f64, fy: f64| Rect::new((w as f64 * fx) as i32 - 60, (h as f64 * fy) as i32 - 20, 120, 40);

    if !popup_only {
        demo.step("Enter (no target): right edge at 45%", FaceCmd::Enter { target: None });
        demo.wait(1.6);
        for (pose, text) in [
            (Pose::Peek, "Hey Kira. Sneaking in."),
            (Pose::Think, "Thinking about the Q4 report…"),
            (Pose::Type, "Typing the search"),
            (Pose::Happy, "Found it."),
            (Pose::Puzzled, "Hmm, that button did nothing. Trying the menu instead."),
        ] {
            demo.step(&format!("Pose {pose:?} + Say"), FaceCmd::Pose(pose));
            demo.face.send(FaceCmd::Say(text.into()));
            demo.wait(2.4);
        }
        demo.step("Target: same edge, lower (glide)", FaceCmd::Target(at(0.80, 0.70)));
        demo.face.send(FaceCmd::Pose(Pose::Think));
        demo.face.send(FaceCmd::Say("Following the work.".into()));
        demo.wait(2.5);
        for (name, r, pose) in [
            ("left", at(0.22, 0.50), Pose::Curious),
            ("bottom", at(0.50, 0.55), Pose::Type),
            ("top", at(0.55, 0.36), Pose::Type),
            ("right", at(0.75, 0.45), Pose::Happy),
        ] {
            demo.step(&format!("Target near the {name} edge"), FaceCmd::Target(r));
            demo.face.send(FaceCmd::Pose(pose));
            demo.face.send(FaceCmd::Say(format!("Over here now ({name}).")));
            demo.wait(3.6);
        }
    }

    demo.step("Approve #1 (Enter = Allow, Esc = Deny; waits 8 s)", FaceCmd::Approve {
        id: 1,
        text: "Send \"Q4 report.xlsx\" to 6 people in Outlook.".into(),
    });
    if !popup_only {
        demo.face.send(FaceCmd::Pose(Pose::Ask));
    }
    if popup_only {
        // Fixed timing in this mode, so screenshots line up.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            demo.wait(3.0 - start.elapsed().as_secs_f64());
        }
    } else {
        match demo.wait(8.0) {
            Some(allow) => println!("          approval answered: allow = {allow}"),
            None => println!("          nobody answered in 8 s; moving on (it is denied at Quit)"),
        }
    }

    if !popup_only {
        demo.step("Leave", FaceCmd::Leave);
        demo.wait(1.6);
        demo.step("CursorSkin(true) for 3 s", FaceCmd::CursorSkin(true));
        demo.wait(3.0);
        demo.step("CursorSkin(false)", FaceCmd::CursorSkin(false));
        demo.wait(0.5);
    }

    demo.step("ShowPopup (bar)", FaceCmd::ShowPopup);
    demo.wait(3.0);
    demo.step("SetInput (voice transcript)", FaceCmd::SetInput("Send the Q4 report to the team".into()));
    demo.wait(2.0);
    demo.step("HidePopup", FaceCmd::HidePopup);
    for line in [
        "you: Send the Q4 report to the team",
        "foxy: On it. I'll find the report in Outlook and send it to the six people on the Q4 thread.",
        "· Opening Outlook",
        "· Searching mail for “Q4 report”",
        "? Send “Q4 report.xlsx” to 6 people",
        "✓ Sent to 6 people",
        "error: Teams did not open, so I skipped the chat message",
    ] {
        demo.face.send(FaceCmd::Log(line.into()));
    }
    demo.face.send(FaceCmd::Busy(true));
    demo.wait(0.5);
    demo.step("ShowPopup while busy (card mode with Stop)", FaceCmd::ShowPopup);
    demo.wait(3.5);
    demo.step("Mic(Listening)", FaceCmd::Mic(foxy_face::Mic::Listening));
    demo.wait(3.0);
    demo.step("Mic(Transcribing)", FaceCmd::Mic(foxy_face::Mic::Transcribing));
    demo.wait(1.5);
    demo.face.send(FaceCmd::Mic(foxy_face::Mic::Off));
    demo.face.send(FaceCmd::Busy(false));
    demo.wait(2.0);

    demo.step("Quit", FaceCmd::Quit);
    demo.wait(0.5);
    drop(demo);
    face.join();
    println!("done; cursors restored");
    Ok(())
}

/// Settings › Model or the welcome window with made-up values, answering the face's requests with fake data
/// (models, local servers; sign-in always "fails"). Nothing is saved and no network or browser is used.
fn windows_only(args: &[String]) -> anyhow::Result<()> {
    let theme = args.get(1).cloned().unwrap_or_else(|| "dark".into());
    // SAFETY: before any other thread exists.
    unsafe { std::env::set_var("FOXY_THEME", &theme) };
    let welcome = args[0] == "welcome";
    let base = if welcome { None } else { args.get(2).filter(|b| b.starts_with("http")).cloned() };
    let secs: f64 = args.last().and_then(|s| s.parse().ok()).unwrap_or(20.0);
    let language = foxy_core::i18n::from_setting(std::env::var("FOXY_LANGUAGE").ok().as_deref()).code().to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let s = foxy_face::Settings {
        language,
        has_key: base.is_some(),
        keys: base.as_ref().map(|b| vec![foxy_core::providers::PROVIDERS[foxy_core::providers::detect(b)].id.to_string()]).unwrap_or_default(),
        model: if base.as_deref().is_some_and(|b| b.contains("anthropic")) { "claude-opus-5-5".into() } else { String::new() },
        base_url: base.unwrap_or_else(|| foxy_core::DEFAULT_BASE_URL.into()),
        theme: theme.clone(),
        fox_size: foxy_face::FoxSize::Medium,
        hotkey: "Win+Shift+F".into(),
        voice_hotkey: "Ctrl+Alt+Space".into(),
        wake_word: true,
        ..Default::default()
    };
    face.send(if welcome { FaceCmd::ShowWelcome(s) } else { FaceCmd::ShowSettings(s) });
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while let Ok(ev) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        println!("event: {ev:?}");
        match ev {
            FaceEvent::ProbeModels { id, settings } => {
                let models = if settings.base_url.contains("anthropic") {
                    ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"].map(String::from).to_vec()
                } else {
                    ["demo-large", "demo-small"].map(String::from).to_vec()
                };
                face.send(FaceCmd::Models(foxy_face::ModelList { id, models: Ok(models), ms: 412 }));
            }
            FaceEvent::FindLocal => face.send(FaceCmd::LocalServers(vec!["ollama".into()])),
            FaceEvent::SignIn { id, .. } => {
                face.send(FaceCmd::SignedIn { id, result: Err("Demo: no real sign-in here".into()) });
            }
            FaceEvent::SaveSettings(_) | FaceEvent::Welcome { .. } | FaceEvent::Quit => break,
            _ => {}
        }
    }
    face.send(FaceCmd::Quit);
    face.join();
    Ok(())
}
