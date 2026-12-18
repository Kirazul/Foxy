//! Walks through everything the face can do. Run with:
//!
//! ```text
//! set FOXY_SHOW_IN_CAPTURE=1   (optional: lets screenshots see Foxy)
//! cargo run -p foxy-face --example face_demo            # the full tour (~50 s)
//! cargo run -p foxy-face --example face_demo -- popup   # only the popup and the approval card (~20 s)
//! cargo run -p foxy-face --example face_demo -- settings dark [base-url] [secs]   # Settings › Model with
//!                                    # made-up values (no base URL: the provider list); nothing is saved
//! cargo run -p foxy-face --example face_demo -- welcome light [secs]   # the first-run window, same way
//! cargo run -p foxy-face --example face_demo -- states dark <dir>   # every state of the chat, Settings as a
//!                                    # page of the chat, the quick bar: one screenshot each (BMP) into <dir>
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
    // The chat keeps its history in a file: a demo never touches the user's own.
    // SAFETY: before any other thread exists.
    unsafe { std::env::set_var("FOXY_CHAT_HISTORY", "off") };
    // Its own saved window state, never the user's (HKCU\Software\Foxy\Test\demo).
    unsafe { std::env::set_var("FOXY_INSTANCE", "demo") };
    // Driven from a shell: never the Alt tap that unlocks the foreground (it would reach the user's window).
    foxy_face::no_input_injection();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("states") {
        return states(&args);
    }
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
    if !welcome {
        face.send(FaceCmd::VoiceModels(fake_models(None)));
    }
    face.send(if welcome { FaceCmd::ShowWelcome(s) } else { FaceCmd::ShowSettings(s) });
    // FOXY_SHOT_DIR: a screenshot of the window after 2 s.
    if let Ok(dir) = std::env::var("FOXY_SHOT_DIR") {
        std::thread::sleep(Duration::from_secs(2));
        let (class, name) = if welcome { ("FoxyFaceWelcome", "welcome") } else { ("FoxyFacePopup", "settings") };
        shots::take(&dir, &format!("{theme}-{name}"), class);
    }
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
            FaceEvent::OllamaList => face.send(FaceCmd::Ollama(Some(fake_ollama()))),
            FaceEvent::VoiceModel { id, download: true } => face.send(FaceCmd::VoiceModels(fake_models(Some(&id)))),
            FaceEvent::CancelVoiceModel => face.send(FaceCmd::VoiceModels(fake_models(None))),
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

/// The speech model catalog as the app reports it (made up: nothing is downloaded); `downloading` shows progress.
fn fake_models(downloading: Option<&str>) -> Vec<foxy_face::VoiceModelInfo> {
    let m = |id: &str, name: &str, langs: &[&str], mb: u64, speed: u8, downloaded: bool, chosen: bool| foxy_face::VoiceModelInfo {
        id: id.into(),
        name: name.into(),
        languages: langs.iter().map(|l| l.to_string()).collect(),
        mb,
        speed,
        downloaded,
        bundled: id == "fastconformer",
        chosen,
        progress: (downloading == Some(id)).then_some(42),
        error: None,
    };
    let many = ["en", "de", "fr", "es", "it", "pt", "nl", "pl", "ru", "uk", "bg", "hr", "cs", "da", "et", "fi", "el", "hu", "lv", "lt", "mt", "ro", "sk", "sl", "sv"];
    vec![
        m("fastconformer", "NeMo FastConformer (English)", &["en"], 107, 0, true, true),
        m("parakeet-v3", "Parakeet TDT 0.6B v3", &many, 489, 2, false, false),
        m("moonshine-tiny", "Moonshine Tiny (English)", &["en"], 30, 0, true, false),
    ]
}

fn fake_ollama() -> foxy_face::OllamaInfo {
    foxy_face::OllamaInfo { models: vec!["llama3.2:3b".into(), "gemma3:4b".into()], pulling: None, error: None }
}

mod shots {
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible};
    use windows::core::BOOL;

    /// The visible top-level window of this process with this class.
    pub fn find(class: &str) -> Option<HWND> {
        struct Want<'a>(&'a str, Option<HWND>);
        unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
            // SAFETY: lp is the Want below, alive for the whole enumeration; plain queries with valid buffers.
            unsafe {
                let want = &mut *(lp.0 as *mut Want);
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let mut buf = [0u16; 128];
                let n = GetClassNameW(h, &mut buf) as usize;
                if pid == std::process::id() && IsWindowVisible(h).as_bool() && String::from_utf16_lossy(&buf[..n]) == want.0 {
                    want.1 = Some(h);
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        let mut want = Want(class, None);
        // SAFETY: the callback only touches `want`.
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut want as *mut Want as isize));
        }
        want.1
    }

    /// Save what the screen shows of window `class` (as the user sees it) to `<dir>/<name>.bmp`.
    pub fn take(dir: &str, name: &str, class: &str) {
        let Some(h) = find(class) else {
            println!("          (no {class} on screen for {name})");
            return;
        };
        let mut r = RECT::default();
        // SAFETY: valid out-pointer; a screen DC and a DIB we own, released before returning.
        unsafe {
            let _ = GetWindowRect(h, &mut r);
            let (w, hh) = (r.right - r.left, r.bottom - r.top);
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -hh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else { return };
            let old = SelectObject(dc, bmp.into());
            let _ = BitBlt(dc, 0, 0, w, hh, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
            let px = std::slice::from_raw_parts(bits as *const u32, (w * hh) as usize);
            let mut f = Vec::with_capacity(54 + px.len() * 4);
            f.extend_from_slice(b"BM");
            f.extend_from_slice(&((54 + px.len() * 4) as u32).to_le_bytes());
            f.extend_from_slice(&[0; 4]);
            f.extend_from_slice(&54u32.to_le_bytes());
            f.extend_from_slice(&40u32.to_le_bytes());
            f.extend_from_slice(&w.to_le_bytes());
            f.extend_from_slice(&(-hh).to_le_bytes());
            f.extend_from_slice(&1u16.to_le_bytes());
            f.extend_from_slice(&32u16.to_le_bytes());
            f.extend_from_slice(&[0; 24]);
            for p in px {
                f.extend_from_slice(&p.to_le_bytes());
            }
            let _ = std::fs::write(format!("{dir}/{name}.bmp"), f);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
    }
}

/// Every state of the chat, one screenshot each: `states <dark|light> <dir>`. Messages only, no real input.
fn states(args: &[String]) -> anyhow::Result<()> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    };
    let theme = args.get(1).cloned().unwrap_or_else(|| "dark".into());
    let dir = args.get(2).cloned().unwrap_or_else(|| ".".into());
    let _ = std::fs::create_dir_all(&dir);
    // SAFETY: before any other thread exists.
    unsafe { std::env::set_var("FOXY_THEME", &theme) };
    let (tx, rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let demo = Demo { face: face.clone(), rx, t0: Instant::now() };
    let shot = |name: &str, class: &str| shots::take(&dir, &format!("{theme}-{name}"), class);
    let chat = "FoxyFacePopup";
    for line in [
        "you: What's the quickest way to rename 200 photos by date?",
        "foxy: **Two good options:**\n- In File Explorer, select them all and press `F2`: they become *name (1)*, *name (2)*…\n- For dates, a PowerShell line does it:\n```\nGet-ChildItem *.jpg | Rename-Item -NewName { $_.LastWriteTime.ToString('yyyy-MM-dd_HHmmss') + '.jpg' }\n```\nMore in [the Microsoft docs](https://learn.microsoft.com/powershell).",
        "you: Open Paint and draw a sun",
    ] {
        demo.face.send(FaceCmd::Log(line.into()));
    }
    demo.step("chat, idle", FaceCmd::ShowChat);
    demo.wait(1.5);
    shot("01-chat-idle", chat);
    demo.step("listening", FaceCmd::Mic(foxy_face::Mic::Listening));
    foxy_face::set_mic_level(0.08);
    demo.wait(0.8);
    shot("02-listening", chat);
    demo.face.send(FaceCmd::Mic(foxy_face::Mic::Off));
    demo.step("thinking", FaceCmd::Busy(true));
    demo.face.send(FaceCmd::Pose(Pose::Think));
    demo.wait(0.9);
    shot("03-thinking", chat);
    for step in ["· Opening Paint", "· Choosing the brush", "· Drawing a circle"] {
        demo.face.send(FaceCmd::Log(step.into()));
    }
    demo.face.send(FaceCmd::Pose(Pose::Type));
    demo.wait(0.9);
    shot("04-acting-step", chat);
    demo.step("looking (task phase)", FaceCmd::TaskStatus(foxy_core::TaskStatus::Looking));
    demo.wait(0.7);
    shot("04b-looking", chat);
    demo.face.send(FaceCmd::TaskStatus(foxy_core::TaskStatus::Retrying { seconds: 3 }));
    demo.wait(0.7);
    shot("04c-retrying", chat);
    // The model's own phases: asking, its latest thought (with the time once it lasts), deciding.
    demo.face.send(FaceCmd::TaskStatus(foxy_core::TaskStatus::Thinking { step: 3 }));
    demo.wait(0.5);
    shot("04d-asking", chat);
    demo.face.send(FaceCmd::TaskStatus(foxy_core::TaskStatus::Reasoning { step: 3, thought: "The Save button is in the File menu, so I'll open that menu first".into() }));
    demo.wait(0.5);
    shot("04e-reasoning", chat);
    demo.wait(3.0);
    shot("04f-reasoning-time", chat);
    demo.face.send(FaceCmd::TaskStatus(foxy_core::TaskStatus::Acting { what: "Clicking \u{201c}Save\u{201d}".into() }));
    demo.step("waiting for the OK", FaceCmd::Approve { id: 7, text: "Save “sun.png” to Pictures?".into() });
    demo.wait(1.2);
    shot("05-waiting", chat);
    shot("05-waiting-card", "FoxyFaceCard");
    demo.face.send(FaceCmd::CancelApproval(7));
    demo.step("paused while you talk", FaceCmd::Paused(true));
    demo.wait(0.8);
    shot("06-paused", chat);
    demo.face.send(FaceCmd::Paused(false));
    demo.face.send(FaceCmd::Log("✓ **Done.** A sun is in Paint.".into()));
    demo.step("done", FaceCmd::Busy(false));
    demo.wait(0.9);
    shot("07-done", chat);
    demo.face.send(FaceCmd::Busy(true));
    demo.face.send(FaceCmd::Log("✗ Stopped: Paint closed before I could save.".into()));
    demo.step("stopped", FaceCmd::Busy(false));
    demo.wait(0.9);
    shot("08-error", chat);
    demo.step("mode: Guide", FaceCmd::Mode(foxy_face::Mode::Guide));
    demo.wait(0.6);
    shot("09-mode-guide", chat);
    demo.face.send(FaceCmd::Mode(foxy_face::Mode::AskFirst));
    if let Some(h) = shots::find(chat) {
        // Bigger, as dragging a corner leaves it: the conversation reflows.
        // SAFETY: a window of this process.
        unsafe {
            let mut r = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut r);
            let _ = SetWindowPos(h, None, 0, 0, (r.right - r.left) * 13 / 10, (r.bottom - r.top) * 11 / 10, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        demo.wait(0.8);
        shot("10-chat-resized", chat);
    }
    // Settings, a page of the chat, with made-up models.
    demo.face.send(FaceCmd::VoiceModels(fake_models(Some("parakeet-v3"))));
    let s = foxy_face::Settings {
        theme: theme.clone(),
        base_url: "http://localhost:11434/v1".into(),
        model: "llama3.2:3b".into(),
        has_key: true,
        keys: vec!["ollama".into()],
        fox_size: foxy_face::FoxSize::Medium,
        hotkey: "Win+Shift+F".into(),
        voice_hotkey: "Ctrl+Alt+Space".into(),
        wake_word: true,
        wake_phrase: "Hey Foxy".into(),
        wake_sensitivity: 60,
        sounds: true,
        sound_volume: 70,
        voice_model: "fastconformer".into(),
        disclosed: String::new(),
        language: foxy_core::i18n::current().code().into(),
        ..Default::default()
    };
    demo.step("Settings (Model)", FaceCmd::ShowSettings(s.clone()));
    demo.face.send(FaceCmd::Ollama(Some(foxy_face::OllamaInfo { pulling: Some(("qwen3:8b".into(), 37)), ..fake_ollama() })));
    demo.face.send(FaceCmd::LocalServers(vec!["ollama".into()]));
    demo.wait(1.0);
    shot("11-settings-model", chat);
    let page = || shots::find(chat).and_then(|c| unsafe { FindWindowExW(Some(c), None, windows::core::w!("FoxyFaceSettings"), windows::core::PCWSTR::null()) }.ok());
    let wheel = |n: i32| {
        if let Some(page) = page() {
            for _ in 0..n {
                // SAFETY: a message to a window of this process.
                unsafe { SendMessageW(page, 0x020A, Some(WPARAM((-120i32 as u16 as usize) << 16)), Some(LPARAM(0))) };
            }
        }
    };
    let esc = || {
        if let Some(page) = page() {
            // SAFETY: as above.
            unsafe { SendMessageW(page, 0x0100, Some(WPARAM(0x1B)), Some(LPARAM(1))) };
        }
    };
    wheel(8);
    demo.wait(0.6);
    shot("12-settings-model-scrolled", chat);
    // The other tabs, as Settings opens on them for screenshots (FOXY_SETTINGS_TAB).
    for (tab, n) in [("voice", 13), ("general", 16)] {
        esc();
        demo.wait(0.3);
        // SAFETY: Rust documents set_var as always safe on Windows.
        unsafe { std::env::set_var("FOXY_SETTINGS_TAB", tab) };
        demo.face.send(FaceCmd::ShowSettings(s.clone()));
        demo.wait(1.0);
        shot(&format!("{n}-settings-{tab}"), chat);
        wheel(4);
        demo.wait(0.6);
        shot(&format!("{}-settings-{tab}-scrolled", n + 1), chat);
        wheel(20);
        demo.wait(0.6);
        shot(&format!("{}-settings-{tab}-end", n + 2), chat);
    }
    // SAFETY: as above.
    unsafe { std::env::remove_var("FOXY_SETTINGS_TAB") };
    esc();
    demo.wait(0.8);
    shot("19-back-to-chat", chat);
    demo.face.send(FaceCmd::HidePopup);
    demo.step("quick bar", FaceCmd::ShowPopup);
    demo.wait(1.0);
    shot("20-bar", chat);
    demo.face.send(FaceCmd::Mic(foxy_face::Mic::Listening));
    demo.wait(0.8);
    shot("21-bar-listening", chat);
    demo.face.send(FaceCmd::Mic(foxy_face::Mic::Off));
    demo.face.send(FaceCmd::HidePopup);
    demo.wait(0.4);
    demo.step("Quit", FaceCmd::Quit);
    drop(demo);
    face.join();
    Ok(())
}
