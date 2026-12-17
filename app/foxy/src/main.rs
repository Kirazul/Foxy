//! `foxy.exe`: one small executable with a few roles.
//!
//! - `foxy`            run Foxy (tray, hotkey Win+Shift+F, voice shortcut Ctrl+Alt+Space, mascot, Settings, agent)
//! - `foxy do "task"`  run one task from the command line and print what happens
//! - `foxy mcp`        MCP server over stdio, for Claude Code, Codex, Cursor…
//! - `foxy doctor`     check that everything Foxy needs works on this PC

#![windows_subsystem = "windows"]

mod app;
mod config;
mod console;
mod doctor;
mod models;
mod signin;

use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

const HELP: &str = "\
Foxy — uses your Windows PC like a person, with any AI model.

USAGE
  foxy                 start Foxy (tray icon; Win+Shift+F: tap = quick bar, double-tap = full chat,
                       hold = talk; Ctrl+Alt+Space: hold = talk, tap = hands-free; right-click the tray
                       icon for Settings)
  foxy do \"<task>\"     run one task now and print each step (risky steps are refused)
  foxy mcp             MCP server over stdio (e.g. `claude mcp add foxy -- foxy mcp`)
  foxy doctor          check this PC: model key and endpoint, voice, screen reading, OCR, microphone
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
";

fn main() {
    // Physical pixels everywhere, on every monitor.
    // SAFETY: called once at startup before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // Whatever happens, never leave the user with Foxy's cursor.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        foxy_face::restore_system_cursors();
        default_hook(info);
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
