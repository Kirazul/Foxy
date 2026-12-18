//! The modern-web pattern pages (`foxy-web/pages/patterns.html`) on the UI Automation route, the one Foxy uses in
//! the user's own browser: each check calls the agent's own tools (run_tool: click, type_text, scroll, hover,
//! set_value, drag, wait, press_keys) the way the model would, and reads the result from the element table.
//!
//! The browser is a separate instance with a throw-away profile (never the user's): Zen (`-no-remote -profile`)
//! by default, or any Firefox-family exe given with `--exe`. Pages are served by the `web_patterns` example
//! (`serve`), started here. Everything opened is closed and the profile deleted at the end.
//!
//! cargo build -p foxy-web --example web_patterns --release
//! cargo run -p foxy-brain --example web_patterns_uia --release [-- <pattern>...]
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_brain::{Host, run_tool};
use foxy_core::{Pose, Rect, Scene};
use foxy_eyes::{Eyes, SnapshotOptions, list_windows};
use foxy_guard::Takeover;
use serde_json::{Value, json};

struct Quiet;

impl Host for Quiet {
    fn say(&self, _: &str) {}
    fn pose(&self, _: Pose) {}
    fn target(&self, _: Rect) {}
    fn approve(&self, _: &str, _: &str) -> bool {
        false
    }
    fn ask(&self, _: &str) -> Option<String> {
        None
    }
    fn driving(&self, _: bool) {}
    fn debug(&self, _: &str) {}
}

struct Ctx<'a> {
    eyes: Eyes,
    takeover: &'a Takeover,
    window: isize,
    calls: usize,
}

impl Ctx<'_> {
    /// The table as the model gets it (with the page notes the agent adds).
    fn scene(&mut self) -> Result<Scene> {
        let mut s = self.eyes.snapshot_window(self.window, &SnapshotOptions { max_elements: 600 })?;
        s.page_notes = foxy_web::user::page_notes(&s);
        Ok(s)
    }

    /// Waits for text like the model would (the wait tool), when it isn't there yet.
    fn wait_for(&mut self, text: &str) -> Result<()> {
        if !self.shows(text)? {
            self.tool("wait", json!({ "until_text": text }))?;
        }
        Ok(())
    }

    fn tool(&mut self, name: &str, args: Value) -> Result<String> {
        self.calls += 1;
        run_tool(&mut self.eyes, &Quiet, self.takeover, self.window, name, args)
    }

    fn id(&mut self, role: Option<&str>, name: &str) -> Result<u32> {
        let s = self.scene()?;
        let ok = |e: &&foxy_core::Element| role.is_none_or(|r| e.role == r);
        s.elements
            .iter()
            .filter(ok)
            .find(|e| e.name == name)
            .or_else(|| s.elements.iter().filter(ok).find(|e| e.name.contains(name)))
            .map(|e| e.id)
            .ok_or_else(|| anyhow!("no {} \"{name}\" on screen", role.unwrap_or("element")))
    }

    fn shows(&mut self, text: &str) -> Result<bool> {
        let s = self.scene()?;
        Ok(s.elements.iter().any(|e| e.name.contains(text) || e.value.as_deref().is_some_and(|v| v.contains(text))))
    }

    fn click(&mut self, role: Option<&str>, name: &str) -> Result<String> {
        let id = self.id(role, name)?;
        self.tool("click", json!({ "id": id }))
    }

    /// Scrolls until `text` shows (pressing a "Load more" button when one is in view), as the model would.
    fn scroll_to(&mut self, text: &str, over: Option<&str>, max: usize) -> Result<String> {
        for step in 0..max {
            if self.shows(text)? {
                return Ok(format!("reached after {step} scroll(s)"));
            }
            if let Ok(id) = self.id(Some("button"), "Load more") {
                self.tool("click", json!({ "id": id }))?;
                continue;
            }
            let mut args = json!({ "amount": 10 });
            if let Some(o) = over {
                args["id"] = json!(self.id(None, o)?);
            }
            self.tool("scroll", args)?;
        }
        bail!("\"{text}\" not reached after {max} scrolls")
    }

    fn open(&mut self, url: &str) -> Result<()> {
        self.tool("press_keys", json!({ "keys": "ctrl+l" }))?;
        self.tool("type_text", json!({ "text": url, "submit": true }))?;
        Ok(())
    }
}

fn need(ok: bool, what: &str) -> Result<()> {
    if ok { Ok(()) } else { bail!("{what}") }
}

fn check(c: &mut Ctx, base: &str, name: &str) -> Result<String> {
    c.open(&format!("{base}/patterns.html?p={name}"))?;
    match name {
        "infinite" => c.scroll_to("Item 87 of the feed", None, 40),
        "loadmore" => c.scroll_to("Result 45", None, 40),
        "virtual" => {
            c.wait_for("Customer 1")?;
            let first = c.scene()?.elements.iter().find(|e| e.name.starts_with("Customer ")).map(|e| e.name.clone()).ok_or_else(|| anyhow!("no rows"))?;
            c.scroll_to("Customer 640", Some(&first), 120)
        }
        "spa" => {
            let r = c.click(Some("link"), "Orders")?;
            if c.shows("Order #1042")? {
                return Ok(format!("data there right after the click: {}", first_line(&r)));
            }
            c.tool("wait", json!({ "until_text": "Order #1042" }))?;
            need(c.shows("Order #1042")?, "the orders never showed")?;
            Ok("needed a wait".into())
        }
        "skeleton" => {
            if c.shows("Report ready")? {
                return Ok("ready right after opening".into());
            }
            c.tool("wait", json!({ "until_text": "Report ready" }))?;
            need(c.shows("Report ready")?, "never ready")?;
            Ok("needed a wait".into())
        }
        "shadow" => {
            let id = c.id(Some("edit"), "Your name")?;
            c.tool("type_text", json!({ "id": id, "text": "Ada" }))?;
            let r = c.click(Some("button"), "Greet")?;
            need(c.shows("Hello Ada")?, &r)?;
            Ok(first_line(&r))
        }
        "iframe" => {
            c.wait_for("Card holder")?;
            let id = c.id(Some("edit"), "Card holder")?;
            c.tool("type_text", json!({ "id": id, "text": "Kira" }))?;
            let r = c.click(Some("button"), "Save holder")?;
            need(c.shows("Saved holder Kira")?, &r)?;
            Ok(first_line(&r))
        }
        "modal" => {
            c.click(Some("button"), "Delete draft")?;
            let r = c.click(Some("button"), "Yes, delete it")?;
            need(c.shows("Draft deleted")?, &r)?;
            Ok(first_line(&r))
        }
        "cookies" => {
            need(c.shows("Reject all")?, "no banner")?;
            let r = c.click(Some("button"), "Reject all")?;
            need(c.shows("Consent: rejected")?, &r)?;
            Ok("declined by clicking Reject all (no automatic decline on this route)".into())
        }
        "sticky" => {
            let r = c.click(Some("button"), "Add to wishlist")?;
            need(c.shows("Wishlist: 1")?, &r)?;
            Ok(first_line(&r))
        }
        "hover" => {
            let id = c.id(Some("link"), "Products")?;
            let h = c.tool("hover", json!({ "id": id }))?;
            if c.id(Some("link"), "Laptops").is_err() {
                bail!("the hover menu did not show in the table; hover said: {}", first_line(&h));
            }
            let r = c.click(Some("link"), "Laptops")?;
            need(c.shows("Category: laptops")?, &r)?;
            Ok(first_line(&r))
        }
        "combobox" => {
            let id = c.id(Some("combobox"), "Country")?;
            let r = c.tool("set_value", json!({ "id": id, "value": "Tunisia" }));
            if !c.shows("Tunisia")? || c.id(Some("combobox"), "Country").is_err() {
                // As the model would next: open it and click the option.
                c.tool("click", json!({ "id": id }))?;
                c.click(None, "Tunisia")?;
            }
            need(c.scene()?.elements.iter().any(|e| e.role == "combobox" && (e.name.contains("Tunisia") || e.value.as_deref() == Some("Tunisia"))), &format!("{r:?}"))?;
            c.click(Some("edit"), "Delivery date")?;
            c.click(Some("button"), "December 15, 2026")?;
            need(c.shows("2026-12-15")?, "date not set")?;
            Ok(match r {
                Ok(r) => first_line(&r),
                Err(e) => format!("set_value failed ({e}); opened it and clicked the option"),
            })
        }
        "editor" => {
            let id = c.id(None, "Message body")?;
            let r = c.tool("type_text", json!({ "id": id, "text": "Hello\nWorld" }))?;
            need(r.contains("exact") || r.contains("verified"), &r)?;
            Ok(first_line(&r))
        }
        "canvas" => {
            let s = c.scene()?;
            if !s.page_notes.iter().any(|n| n.contains("canvas")) {
                let roles: Vec<String> = s.elements.iter().map(|e| format!("{} {:?} {}x{}", e.role, e.name, e.rect.w, e.rect.h)).collect();
                bail!("not detected; table: {}", roles.join(", "));
            }
            Ok("detected".into())
        }
        "drag" => {
            let (a, b) = (c.id(None, "Write report")?, c.id(None, "Done column")?);
            let r = c.tool("drag", json!({ "from": a, "to": b }))?;
            need(c.shows("Done: 1")?, &r)?;
            let (k, g) = (c.id(None, "Volume")?, c.id(None, "Volume 75 mark")?);
            let r2 = c.tool("drag", json!({ "from": k, "to": g }))?;
            need(c.shows("Volume: 7")?, &r2)?;
            Ok(format!("{} | {}", first_line(&r), first_line(&r2)))
        }
        "captcha" | "login" => {
            let s = c.scene()?;
            let word = if name == "login" { "sign-in" } else { "CAPTCHA" };
            need(s.page_notes.iter().any(|n| n.contains(word)), "not detected")?;
            Ok(format!("detected: {}", s.page_notes.join("; ")))
        }
        _ => bail!("not run on this route"),
    }
}

/// Ends the browser processes started on this example's own profile (and no other).
fn kill_mine(exe: &str, profile: &std::path::Path) {
    let filter = format!("Name='{}' AND CommandLine LIKE '%{}%'", std::path::Path::new(exe).file_name().unwrap_or_default().to_string_lossy(), profile.file_name().unwrap_or_default().to_string_lossy());
    let _ = Command::new("powershell").args(["-NoProfile", "-Command", &format!("Get-CimInstance Win32_Process -Filter \"{filter}\" | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}")]).status();
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(140).collect()
}

const PATTERNS: &[&str] = &[
    "infinite", "loadmore", "virtual", "spa", "skeleton", "shadow", "iframe", "modal", "cookies", "sticky", "hover", "combobox", "editor",
    "canvas", "drag", "captcha", "login",
];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = args.windows(2).find(|w| w[0] == "--exe").map(|w| w[1].clone()).unwrap_or_else(|| r"C:\Program Files\Zen Browser\zen.exe".into());
    let only: Vec<&str> = args.iter().map(String::as_str).filter(|a| PATTERNS.contains(a)).collect();
    // The pages, from the web_patterns example.
    let server_exe = std::env::current_exe()?.parent().and_then(|d| d.parent()).and_then(|d| d.parent()).map(|d| d.join("release/examples/web_patterns.exe")).ok_or_else(|| anyhow!("no target dir"))?;
    let mut server = Command::new(&server_exe).arg("serve").stdout(Stdio::piped()).spawn().map_err(|e| anyhow!("start {}: {e}", server_exe.display()))?;
    let mut line = String::new();
    BufReader::new(server.stdout.take().ok_or_else(|| anyhow!("no server output"))?).read_line(&mut line)?;
    let base = line.split_whitespace().nth(1).and_then(|u| u.split("/patterns").next()).ok_or_else(|| anyhow!("server said {line:?}"))?.to_string();

    let profile = std::env::temp_dir().join(format!("foxy-patterns-zen-{}", std::process::id()));
    std::fs::create_dir_all(&profile)?;
    std::fs::write(
        profile.join("user.js"),
        "user_pref(\"browser.shell.checkDefaultBrowser\", false);\nuser_pref(\"browser.aboutwelcome.enabled\", false);\n\
         user_pref(\"zen.welcome-screen.seen\", true);\nuser_pref(\"datareporting.policy.dataSubmissionEnabled\", false);\n\
         user_pref(\"browser.startup.homepage_override.mstone\", \"ignore\");\nuser_pref(\"trailhead.firstrun.didSeeAboutWelcome\", true);\n",
    )?;
    if args.iter().any(|a| a == "--look") {
        // Without any input (for when the PC is in use): each page in a fresh window, read only.
        let mut eyes = Eyes::new()?;
        let checks: &[(&str, &str)] = &[("canvas", "note:canvas"), ("captcha", "note:CAPTCHA"), ("login", "note:sign-in"), ("iframe", "Card holder"), ("virtual", "Customer 1"), ("shadow", "Your name"), ("cookies", "Reject all"), ("modal", "Delete draft")];
        for (name, want) in checks {
            let before: Vec<isize> = list_windows().into_iter().map(|w| w.hwnd).collect();
            let mut child = Command::new(&exe).args(["-no-remote", "-new-instance", "-profile"]).arg(&profile).arg(format!("{base}/patterns.html?p={name}")).spawn()?;
            let t = Instant::now();
            let mut window = None;
            let mut ok = false;
            let mut seen = String::new();
            while t.elapsed() < Duration::from_secs(25) && !ok {
                std::thread::sleep(Duration::from_millis(300));
                if window.is_none() {
                    window = list_windows().into_iter().find(|w| !before.contains(&w.hwnd) && (w.title.contains("Pattern") || w.title.contains("Just a moment"))).map(|w| w.hwnd);
                }
                let Some(w) = window else { continue };
                let Ok(mut sc) = eyes.snapshot_window(w, &SnapshotOptions { max_elements: 600 }) else { continue };
                sc.page_notes = foxy_web::user::page_notes(&sc);
                ok = match want.strip_prefix("note:") {
                    Some(word) => sc.page_notes.iter().any(|n| n.contains(word)),
                    None => sc.elements.iter().any(|e| e.name.contains(want)),
                };
                seen = sc.elements.iter().skip_while(|e| e.role != "document").take(12).map(|e| format!("{} {:?} {}x{}", e.role, e.name, e.rect.w, e.rect.h)).collect::<Vec<_>>().join(", ");
            }
            println!("{} {name:<8} {want:<14} {:>5} ms{}", if ok { "PASS" } else { "FAIL" }, t.elapsed().as_millis(), if ok { String::new() } else { format!("  table: {seen}") });
            if let Some(w) = window {
                // SAFETY: WM_CLOSE to the window this example's browser opened.
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(windows::Win32::Foundation::HWND(w as *mut _)), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, Default::default(), Default::default());
                }
            }
            std::thread::sleep(Duration::from_secs(2));
            let _ = child.kill();
            kill_mine(&exe, &profile);
            std::thread::sleep(Duration::from_millis(500));
        }
        let _ = server.kill();
        let _ = std::fs::remove_dir_all(&profile);
        return Ok(());
    }
    let before: Vec<isize> = list_windows().into_iter().map(|w| w.hwnd).collect();
    let mut child = Command::new(&exe).args(["-no-remote", "-new-instance", "-profile"]).arg(&profile).arg(format!("{base}/patterns.html?p=login")).spawn()?;
    let until = Instant::now() + Duration::from_secs(30);
    let window = loop {
        if let Some(w) = list_windows().into_iter().find(|w| !before.contains(&w.hwnd) && w.title.contains("Pattern")) {
            break w.hwnd;
        }
        if Instant::now() > until {
            bail!("the browser window did not come up");
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    std::thread::sleep(Duration::from_millis(1500));
    let takeover = Takeover::start();
    let mut c = Ctx { eyes: Eyes::new()?, takeover: &takeover, window, calls: 0 };
    let mut passed = 0;
    let list: Vec<&str> = PATTERNS.iter().copied().filter(|p| only.is_empty() || only.contains(p)).collect();
    for name in &list {
        if takeover.taken_over() {
            println!("stopped: {}", takeover.reason());
            break;
        }
        takeover.reset();
        let (t, calls) = (Instant::now(), c.calls);
        let r = check(&mut c, &base, name);
        let (ms, n) = (t.elapsed().as_millis(), c.calls - calls);
        match r {
            Ok(r) => {
                passed += 1;
                println!("PASS {name:<9} {ms:>6} ms {n:>3} tool calls  {}", first_line(&r));
            }
            Err(e) => println!("FAIL {name:<9} {ms:>6} ms {n:>3} tool calls  {}", format!("{e:#}").lines().next().unwrap_or("").chars().take(200).collect::<String>()),
        }
    }
    println!("{passed}/{} patterns pass on the UI Automation route", list.len());
    takeover.arm(false);
    // Close what this example opened: its own browser instance (by its profile) and the page server.
    // SAFETY: WM_CLOSE to the window this example's browser opened.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(windows::Win32::Foundation::HWND(window as *mut _)), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, Default::default(), Default::default());
    }
    std::thread::sleep(Duration::from_secs(2));
    let _ = child.kill();
    kill_mine(&exe, &profile);
    let _ = server.kill();
    std::thread::sleep(Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&profile);
    Ok(())
}
