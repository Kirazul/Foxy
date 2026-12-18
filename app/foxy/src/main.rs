//! `foxy.exe`: one small executable with a few roles.
//!
//! - `foxy`            run Foxy (tray, hotkey Win+Shift+F, voice shortcut Ctrl+Alt+Space, mascot, Settings, agent)
//! - `foxy do "task"`  run one task from the command line and print what happens
//! - `foxy mcp`        MCP server over stdio, for Claude Code, Codex, Cursor…
//! - `foxy doctor`     check that everything Foxy needs works on this PC
//! - `foxy bench`      measure where the time goes (see bench.rs)

#![windows_subsystem = "windows"]

mod app;
mod bench;
mod config;
mod console;
mod doctor;
mod env;
mod knowledge;
mod models;
mod relaunch;
mod secrets;
mod signin;

use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

const HELP: &str = "\
Foxy — uses your Windows PC like a person, with any AI model.

USAGE
  foxy                 start Foxy (tray icon; Win+Shift+F: tap = quick bar, double-tap = full chat,
                       hold = talk; Ctrl+Alt+Space: hold = talk, tap = hands-free; right-click the tray
                       icon for Settings)
  foxy do \"<task>\"     run one task now and print each step (risky steps are refused)
  foxy bench [--model N] [--clocks]
                      measure where the time goes (offline; N model calls; the clocks of real tasks)
  foxy mcp             MCP server over stdio (e.g. `claude mcp add foxy -- foxy mcp`)
  foxy knowledge add <folder> | remove <folder> | search <words> | stats
                      your own guides (txt, md, docx, pdf) and what Foxy knows, with sources and timings
  foxy learned [forget <n>|all]
                      what Foxy learned from experience (procedures only), and forgetting it
  foxy doctor          check this PC: model key and endpoint, voice, screen reading, OCR, microphone
  foxy env [--why]     what Foxy knows about this PC (language, keyboard, browser, most used apps) and how it
                       sees each open app (technology, strategy, table size, readiness)
  foxy --version

SETTINGS (the Settings window saves these in your user environment; setx works too)
  FOXY_API_KEY / GROQ_API_KEY   API key (Groq by default)
  FOXY_BASE_URL                 https://api.anthropic.com/v1 (Claude API) or any OpenAI-compatible endpoint
                                (default https://api.groq.com/openai/v1)
  FOXY_MODEL                    agent model (default openai/gpt-oss-120b)
  FOXY_REASONING                thinking effort: low, medium or high
  FOXY_HOTKEY                   e.g. Ctrl+Alt+F (default Win+Shift+F)
  FOXY_VOICE_HOTKEY             voice shortcut (default Ctrl+Alt+Space, else Ctrl+Alt+V); speech is
                                always recognised offline on this PC
  FOXY_WAKE_WORD=0              don't listen for \"Foxy\" (on by default; the mic is then released)
  FOXY_FOX_SIZE / FOXY_THEME    small|medium|large, system|dark|light
  FOXY_FULL_ACCESS=1            risky steps run without asking (still logged; takeover and hard blocks stay)
  FOXY_READ_ONLY=1              Foxy can look but never act
  FOXY_KNOWLEDGE_DIR            folders of your own guides, separated by ;
  FOXY_KNOWLEDGE=0              no built-in or live knowledge (to compare)
  FOXY_WEB_LOOKUP=0             never look things up on the web (on by default, only when local knowledge
                                isn't sure; only general how-to words are sent)
  FOXY_LEARN=0                  don't learn from experience
  FOXY_SEARCH_ENGINE            google (default), bing, duckduckgo, ecosia, brave, qwant, startpage…
                                (also learned when you say e.g. \"always search with Bing\")
  FOXY_AWARE=0                  ignore this PC's profile and the apps' technologies (to compare)
  FOXY_BUS=0                    settle by polling instead of app events and screen changes (to compare)
";

/// Lets go of the modifier keys and mouse buttons that are down (Foxy may have pressed them when it crashed).
fn release_held_input() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let keys = [VK_LSHIFT, VK_RSHIFT, VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];
    let mut events: Vec<INPUT> = Vec::new();
    for vk in keys {
        // SAFETY: reads the key state; no pointers.
        if unsafe { GetAsyncKeyState(vk.0 as i32) } < 0 {
            let mut i = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
            i.Anonymous.ki = KEYBDINPUT { wVk: vk, dwFlags: KEYEVENTF_KEYUP, ..Default::default() };
            events.push(i);
        }
    }
    for (vk, up) in [(VK_LBUTTON, MOUSEEVENTF_LEFTUP), (VK_RBUTTON, MOUSEEVENTF_RIGHTUP), (VK_MBUTTON, MOUSEEVENTF_MIDDLEUP)] {
        // SAFETY: as above.
        if unsafe { GetAsyncKeyState(vk.0 as i32) } < 0 {
            let mut i = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            i.Anonymous.mi = MOUSEINPUT { dwFlags: up, ..Default::default() };
            events.push(i);
        }
    }
    if !events.is_empty() {
        // SAFETY: a valid slice of fully initialized INPUT structures.
        unsafe {
            SendInput(&events, size_of::<INPUT>() as i32);
        }
    }
}

/// Appends the panic to `%LOCALAPPDATA%\Foxy\crash.log` and returns a one-line version for the user.
fn crash_note(panic: &str) -> String {
    let line = panic.lines().next().unwrap_or("").chars().take(300).collect::<String>();
    if let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Foxy")) {
        let _ = std::fs::create_dir_all(&dir);
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let backtrace = std::backtrace::Backtrace::force_capture();
        let entry = format!("--- {at} foxy {}\n{panic}\n{backtrace}\n", env!("CARGO_PKG_VERSION"));
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            let _ = f.write_all(entry.as_bytes());
        }
    }
    line
}

fn main() {
    // Physical pixels everywhere, on every monitor.
    // SAFETY: called once at startup before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // Whatever happens, never leave the user with Foxy's cursor or a key Foxy was holding. With panic = "abort"
    // the process ends right after this hook: keep a note of why, and tell the user in the GUI build.
    let gui = matches!(std::env::args().nth(1).as_deref(), None | Some("run"));
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        foxy_face::restore_system_cursors();
        release_held_input();
        let note = crash_note(&info.to_string());
        default_hook(info);
        if gui {
            let text = format!("Foxy ran into a problem and has to close. Sorry!\n\nDetails: {note}");
            // SAFETY: plain modal message box with valid strings.
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    None,
                    &windows::core::HSTRING::from(text),
                    windows::core::w!("Foxy"),
                    windows::Win32::UI::WindowsAndMessaging::MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
                );
            }
        }
    }));

    config::import_saved_settings();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("run") => app::run(),
        Some("mcp") => foxy_mcp::serve_stdio().map(|_| 0),
        Some("do") => {
            console::attach();
            console::run_task(&args[1..].join(" "))
        }
        Some("bench") => {
            console::attach();
            bench::run(&args[1..])
        }
        Some("knowledge") => {
            console::attach();
            knowledge::run(&args[1..])
        }
        Some("learned") => {
            console::attach();
            knowledge::learned(&args[1..])
        }
        Some("--read-setting") => knowledge::read_setting(args.get(1).map(String::as_str).unwrap_or_default()),
        Some("--read-console") => env::read_console(args.get(1).map(String::as_str).unwrap_or_default()),
        Some("env") => {
            console::attach();
            env::run()
        }
        Some("doctor") => {
            console::attach();
            doctor::run()
        }
        Some("-V" | "--version" | "version") => {
            console::attach();
            println!("foxy {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some(_) => {
            console::attach();
            print!("{HELP}");
            Ok(if matches!(args[0].as_str(), "-h" | "--help" | "help") { 0 } else { 2 })
        }
    };
    let code = code.unwrap_or_else(|e| {
        console::attach();
        eprintln!("foxy: {e:#}");
        1
    });
    foxy_face::restore_system_cursors();
    std::process::exit(code);
}
