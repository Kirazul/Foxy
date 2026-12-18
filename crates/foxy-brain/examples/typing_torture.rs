//! Typing torture test: Foxy's type_text (the agent's own code path, shared cursor) into every kind of field,
//! with the texts that broke before (line breaks, tabs, emoji, accents, AZERTY AltGr characters, literal "\n",
//! long text, Enter to submit). Checks what each field really holds afterwards, exactly, and how many submits
//! the page saw; reports pass rates and time per action (median / p95).
//!
//! Fields: a local page in Edge with a throw-away profile (input, textarea, contenteditable, a chat box where
//! Enter sends, a search box with suggestions, an input mask, a React-style controlled input, an input in an
//! iframe), this example's own Win32 window (single-line and multi-line EDIT), and Notepad on a temporary file.
//! Everything it opens is closed at the end; the profile and the file are deleted.
//!
//! cargo run -p foxy-brain --example typing_torture --release [-- quick] [-- web|win32|notepad]

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_brain::{Host, run_tool};
use foxy_core::{Pose, Rect};
use foxy_eyes::{Eyes, SnapshotOptions, list_windows};
use foxy_guard::Takeover;
use serde_json::json;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_WANTRETURN, MSG, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage,
    WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::w;

struct Quiet;

impl Host for Quiet {
    fn say(&self, _: &str) {}
    fn pose(&self, _: Pose) {}
    fn target(&self, _: Rect) {}
    fn approve(&self, action: &str, reason: &str) -> bool {
        println!("    (guard asked: {action}: {reason}; answered no)");
        false
    }
    fn ask(&self, _: &str) -> Option<String> {
        None
    }
    fn driving(&self, _: bool) {}
    fn debug(&self, text: &str) {
        if std::env::var("TT_DEBUG").is_ok() {
            println!("    debug: {text}");
        }
    }
}

/// One case: a field, the text, Enter after it, and what must be there afterwards.
struct Case {
    field: &'static str,
    name: &'static str,
    text: String,
    submit: bool,
    method: &'static str,
    expect: String,
    /// (title key, count) of submits the page must have seen, for web fields.
    submits: Option<(&'static str, u32)>,
}

struct Outcome {
    field: &'static str,
    name: &'static str,
    method: &'static str,
    pass: bool,
    ms: u128,
    detail: String,
}

const LONG_WORDS: &str = "The quick brown fox jumps over the lazy dog while Foxy types every letter exactly once. ";

fn texts() -> Vec<(&'static str, String)> {
    vec![
        ("simple", "hello world".into()),
        ("accents", "café crème à l'été, Noël, ça va, où, ÉÈÊ".into()),
        ("azerty", "@ # { } [ ] \\ | ~ ^ ` €".into()),
        ("emoji", "Foxy 🦊 draws ✏️ ok 👍🏽".into()),
        ("literal-backslash-n", "a\\nb then c\\td".into()),
        ("long", LONG_WORDS.repeat(7).trim_end().to_string()),
    ]
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").trim_end_matches('\n').to_string()
}

fn web_cases(methods: &[&'static str]) -> Vec<Case> {
    let mut v = Vec::new();
    for &method in methods {
        for field in ["Plain input", "Search box", "Controlled", "Frame input", "Text area", "Rich editor"] {
            for (name, text) in texts() {
                v.push(Case { field, name, expect: text.clone(), text, submit: false, method, submits: None });
            }
        }
        for field in ["Text area", "Rich editor", "Chat box"] {
            let text = "line one\nline two\nline three".to_string();
            v.push(Case { field, name: "multi-line", expect: text.clone(), text, submit: false, method, submits: Some(("chat", 0)) });
        }
        v.push(Case { field: "Text area", name: "tab", text: "col1\tcol2".into(), expect: "col1\tcol2".into(), submit: false, method, submits: None });
        v.push(Case { field: "Phone", name: "mask", text: "0612345678".into(), expect: "06 12 34 56 78".into(), submit: false, method, submits: None });
        v.push(Case { field: "Search box", name: "submit", text: "search me".into(), expect: "search me".into(), submit: true, method, submits: Some(("search", 1)) });
        v.push(Case { field: "Plain input", name: "trailing-newline", text: "go\n".into(), expect: "go".into(), submit: false, method, submits: Some(("plain", 1)) });
        v.push(Case {
            field: "Chat box",
            name: "multi-line+submit",
            text: "first line\nsecond line".into(),
            expect: "first line\nsecond line".into(),
            submit: true,
            method,
            submits: Some(("chat", 1)),
        });
    }
    v
}

fn win32_cases(methods: &[&'static str]) -> Vec<Case> {
    let mut v = Vec::new();
    for &method in methods {
        for field in ["Win32 single", "Win32 multi"] {
            for (name, text) in texts() {
                v.push(Case { field, name, expect: text.clone(), text, submit: false, method, submits: None });
            }
        }
        let text = "line one\r\nline two\r\nline three".to_string();
        v.push(Case { field: "Win32 multi", name: "multi-line", expect: text.clone(), text: "line one\nline two\nline three".into(), submit: false, method, submits: None });
        v.push(Case { field: "Win32 multi", name: "tab", text: "col1\tcol2".into(), expect: "col1\tcol2".into(), submit: false, method, submits: None });
    }
    v
}

fn notepad_cases(methods: &[&'static str]) -> Vec<Case> {
    let mut v = Vec::new();
    for &method in methods {
        for (name, text) in texts() {
            v.push(Case { field: "Notepad", name, expect: text.clone(), text, submit: false, method, submits: None });
        }
        let text = "line one\nline two\nline three".to_string();
        v.push(Case { field: "Notepad", name: "multi-line", expect: text.clone(), text, submit: false, method, submits: None });
        v.push(Case { field: "Notepad", name: "tab", text: "col1\tcol2".into(), expect: "col1\tcol2".into(), submit: false, method, submits: None });
    }
    v
}

/// The element of a field: by name, else (Notepad) the document.
fn field_id(eyes: &mut Eyes, window: isize, field: &str) -> Result<foxy_core::Element> {
    let scene = eyes.snapshot_window(window, &SnapshotOptions { max_elements: 400 })?;
    let found = scene.elements.iter().find(|e| e.name == field && matches!(e.role.as_str(), "edit" | "document" | "combobox"));
    let found = found.or_else(|| (field == "Notepad").then(|| scene.elements.iter().find(|e| matches!(e.role.as_str(), "document" | "edit"))).flatten());
    found.cloned().ok_or_else(|| anyhow!("no field \"{field}\" on screen"))
}

/// The start of a text with line breaks and tabs shown escaped.
fn clip(s: &str) -> String {
    let s: String = s.chars().take(90).collect();
    format!("{s:?}")
}

fn title_count(title: &str, key: &str) -> u32 {
    let mut parts = title.split('|').map(str::trim);
    // The browser adds its own name after the last part ("plain 1 - Microsoft Edge"): only the leading digits count.
    let digits = |n: &str| n.trim().chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok();
    parts.find_map(|p| p.strip_prefix(key).and_then(digits)).unwrap_or(0)
}

fn run_cases(eyes: &mut Eyes, takeover: &Takeover, window: isize, cases: &[Case], clear: &dyn Fn(&mut Eyes) -> Result<()>) -> Vec<Outcome> {
    let host = Quiet;
    let mut out = Vec::new();
    let filter = std::env::var("TT_ONLY").ok();
    for c in cases {
        if filter.as_deref().is_some_and(|f| !format!("{} / {} / {}", c.field, c.name, c.method).contains(f)) {
            continue;
        }
        if takeover.taken_over() {
            println!("stopped: {}", takeover.reason());
            break;
        }
        takeover.reset();
        if let Err(e) = clear(eyes) {
            println!("  could not clear before {} / {}: {e:#}", c.field, c.name);
            continue;
        }
        std::thread::sleep(Duration::from_millis(150));
        let el = match field_id(eyes, window, c.field) {
            Ok(e) => e,
            Err(e) => {
                out.push(Outcome { field: c.field, name: c.name, method: c.method, pass: false, ms: 0, detail: format!("{e:#}") });
                continue;
            }
        };
        let mut args = json!({ "id": el.id, "text": c.text, "submit": c.submit });
        if c.method != "auto" {
            args["method"] = json!(c.method);
        }
        let t = Instant::now();
        let result = run_tool(eyes, &host, takeover, window, "type_text", args);
        let ms = t.elapsed().as_millis();
        std::thread::sleep(Duration::from_millis(350));
        let scene = eyes.snapshot_window(window, &SnapshotOptions { max_elements: 400 }).ok();
        // The editors' DOM text comes from the page's mirror of their innerText.
        let truth = match c.field {
            "Rich editor" => "Rich editor text",
            "Chat box" => "Chat box text",
            f => f,
        };
        let now = field_id(eyes, window, truth).ok().and_then(|e| eyes.field_text(&e).ok().flatten()).unwrap_or_default();
        let mut problems = Vec::new();
        if norm(&now) != norm(&c.expect) {
            let (got, want) = (norm(&now), norm(&c.expect));
            let at = got.chars().zip(want.chars()).take_while(|(a, b)| a == b).count();
            let from = |t: &str| clip(&t.chars().skip(at.saturating_sub(10)).collect::<String>());
            problems.push(format!(
                "field holds {} chars, expected {}; first difference at char {at}: {} instead of {}",
                got.chars().count(),
                want.chars().count(),
                from(&got),
                from(&want)
            ));
        }
        if let (Some((key, want)), Some(s)) = (c.submits, scene.as_ref()) {
            let got = title_count(&s.window_title, key);
            if got != want {
                problems.push(format!("{key} submits {got}, expected {want}"));
            }
        }
        if let Err(e) = &result {
            problems.push(format!("error: {e:#}"));
        }
        let pass = problems.is_empty();
        let detail = if pass { result.unwrap_or_default() } else { problems.join("; ") };
        println!("  {} {:<13} {:<20} {:<6} {:>6} ms  {}", if pass { "PASS" } else { "FAIL" }, c.field, c.name, c.method, ms, foxy_core::clip(&detail, 260));
        out.push(Outcome { field: c.field, name: c.name, method: c.method, pass, ms, detail });
    }
    out
}

fn wait_window(title_part: &str, timeout: Duration, not: &[isize]) -> Result<isize> {
    let until = Instant::now() + timeout;
    while Instant::now() < until {
        if let Some(w) = list_windows().into_iter().find(|w| w.title.contains(title_part) && !not.contains(&w.hwnd)) {
            return Ok(w.hwnd);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("no window \"{title_part}\" came up")
}

fn close(hwnd: isize) {
    // SAFETY: posting WM_CLOSE to a window this example opened.
    let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

fn web(eyes: &mut Eyes, takeover: &Takeover, methods: &[&'static str], scratch: &std::path::Path) -> Result<Vec<Outcome>> {
    let page = scratch.join("torture.html");
    std::fs::write(&page, include_str!("torture.html"))?;
    let profile = scratch.join("edge-torture-profile");
    let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
    let before: Vec<isize> = list_windows().into_iter().map(|w| w.hwnd).collect();
    let url = format!("file:///{}", page.to_string_lossy().replace('\\', "/"));
    let mut child = std::process::Command::new(edge)
        .args([
            &format!("--user-data-dir={}", profile.display()),
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--new-window",
            &url,
        ])
        .spawn()?;
    let window = wait_window("Foxy typing torture", Duration::from_secs(20), &before);
    let result = window.map(|window| {
        std::thread::sleep(Duration::from_millis(1500));
        let clear = |eyes: &mut Eyes| -> Result<()> {
            let scene = eyes.snapshot_window(window, &SnapshotOptions { max_elements: 400 })?;
            let b = scene.elements.iter().find(|e| e.name == "Clear all").ok_or_else(|| anyhow!("no Clear all button"))?.clone();
            eyes.invoke(&b)?;
            Ok(())
        };
        let cases = web_cases(methods);
        let out = run_cases(eyes, takeover, window, &cases, &clear);
        close(window);
        out
    });
    std::thread::sleep(Duration::from_millis(1500));
    let _ = child.try_wait().map(|s| if s.is_none() { let _ = child.kill(); });
    std::thread::sleep(Duration::from_millis(1000));
    let _ = std::fs::remove_dir_all(&profile);
    let _ = std::fs::remove_file(&page);
    result
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        // SAFETY: ends this thread's loop.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    // SAFETY: default handling for our own window.
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

/// This example's own window with a single-line and a multi-line EDIT (each named by the label before it).
fn win32_window() -> Result<(isize, isize, isize)> {
    // SAFETY: creating our own windows with a proc that lives for the program.
    unsafe {
        let cls = WNDCLASSW { lpfnWndProc: Some(proc_), lpszClassName: w!("FoxyTortureEdits"), ..Default::default() };
        RegisterClassW(&cls);
        let top = CreateWindowExW(
            Default::default(),
            w!("FoxyTortureEdits"),
            w!("Foxy torture Win32"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            260,
            220,
            720,
            380,
            None,
            None,
            None,
            None,
        )?;
        let child = |class: windows::core::PCWSTR, text: windows::core::PCWSTR, style: WINDOW_STYLE, y: i32, h: i32| {
            CreateWindowExW(Default::default(), class, text, WS_CHILD | WS_VISIBLE | style, 12, y, 680, h, Some(top), None, None, None)
        };
        child(w!("STATIC"), w!("Win32 single"), WINDOW_STYLE(0), 10, 20)?;
        let single = child(w!("EDIT"), w!(""), WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32), 32, 26)?;
        child(w!("STATIC"), w!("Win32 multi"), WINDOW_STYLE(0), 70, 20)?;
        let multi = child(
            w!("EDIT"),
            w!(""),
            WS_BORDER | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            92,
            220,
        )?;
        Ok((top.0 as isize, single.0 as isize, multi.0 as isize))
    }
}

fn summary(all: &[Outcome]) {
    println!("\n== summary ==");
    let mut groups: Vec<(&str, &str)> = all.iter().map(|o| (o.field, o.method)).collect();
    groups.dedup();
    groups.sort();
    groups.dedup();
    for (field, method) in groups {
        let g: Vec<&Outcome> = all.iter().filter(|o| o.field == field && o.method == method).collect();
        let pass = g.iter().filter(|o| o.pass).count();
        println!("{field:<13} {method:<6} {pass}/{} pass", g.len());
    }
    let mut ms: Vec<u128> = all.iter().map(|o| o.ms).collect();
    ms.sort();
    let pct = |p: f64| ms.get(((ms.len() as f64 - 1.0) * p).round() as usize).copied().unwrap_or(0);
    let pass = all.iter().filter(|o| o.pass).count();
    println!(
        "ALL: {pass}/{} pass ({:.1}%) | time per type_text: median {} ms, p95 {} ms, max {} ms",
        all.len(),
        100.0 * pass as f64 / all.len().max(1) as f64,
        pct(0.5),
        pct(0.95),
        pct(1.0)
    );
    for o in all.iter().filter(|o| !o.pass) {
        println!("  FAIL {} / {} / {}: {}", o.field, o.name, o.method, o.detail);
    }
}

fn main() -> Result<()> {
    // SAFETY: process-wide setting made once at start.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware()
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("serve-edits") {
        win32_window()?;
        let mut msg = MSG::default();
        // SAFETY: the standard message loop of this process's only window; WM_CLOSE destroys it and ends the loop.
        unsafe {
            while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        return Ok(());
    }
    let quick = args.iter().any(|a| a == "quick");
    let only = |what: &str| !args.iter().any(|a| matches!(a.as_str(), "web" | "win32" | "notepad")) || args.iter().any(|a| a == what);
    let methods: &[&'static str] = if quick { &["auto"] } else { &["auto", "keys"] };
    let scratch = std::env::var("TT_SCRATCH").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let takeover = Takeover::start();
    let mut eyes = Eyes::new()?;
    let mut all = Vec::new();

    if only("web") {
        println!("== web page in Edge (throw-away profile) ==");
        match web(&mut eyes, &takeover, methods, &scratch) {
            Ok(o) => all.extend(o),
            Err(e) => println!("web: {e:#}"),
        }
    }

    if only("win32") {
        // The EDIT window lives in a child process, as any app would (UI Automation into one's own process is slow).
        println!("== Win32 EDIT controls ==");
        let before: Vec<isize> = list_windows().into_iter().map(|w| w.hwnd).collect();
        let mut child = std::process::Command::new(std::env::current_exe()?).arg("serve-edits").spawn()?;
        match wait_window("Foxy torture Win32", Duration::from_secs(10), &before) {
            Ok(top) => {
                std::thread::sleep(Duration::from_millis(300));
                let clear = move |eyes: &mut Eyes| -> Result<()> {
                    for f in ["Win32 single", "Win32 multi"] {
                        let e = field_id(eyes, top, f)?;
                        eyes.set_value(&e, "")?;
                    }
                    Ok(())
                };
                all.extend(run_cases(&mut eyes, &takeover, top, &win32_cases(methods), &clear));
                close(top);
            }
            Err(e) => println!("win32: {e:#}"),
        }
        std::thread::sleep(Duration::from_millis(500));
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
    }

    if only("notepad") {
        println!("== Notepad (temporary file) ==");
        let file = scratch.join(format!("foxy-torture-{}.txt", std::process::id()));
        std::fs::write(&file, "")?;
        let stem = file.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let before: Vec<isize> = list_windows().into_iter().map(|w| w.hwnd).collect();
        let mut child = std::process::Command::new("notepad.exe").arg(&file).spawn()?;
        match wait_window(&stem, Duration::from_secs(15), &before) {
            Ok(window) => {
                std::thread::sleep(Duration::from_millis(800));
                let host = Quiet;
                let clear = |eyes: &mut Eyes| -> Result<()> {
                    run_tool(eyes, &host, &takeover, window, "press_keys", json!({ "keys": "ctrl+a delete" })).map(|_| ())
                };
                all.extend(run_cases(&mut eyes, &takeover, window, &notepad_cases(methods), &clear));
                // Leave the file empty and saved so Notepad closes without asking.
                let _ = clear(&mut eyes);
                let _ = run_tool(&mut eyes, &host, &takeover, window, "press_keys", json!({ "keys": "ctrl+s" }));
                std::thread::sleep(Duration::from_millis(600));
                close(window);
            }
            Err(e) => println!("notepad: {e:#}"),
        }
        std::thread::sleep(Duration::from_millis(1000));
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = std::fs::remove_file(&file);
    }
    takeover.arm(false);
    summary(&all);
    Ok(())
}
