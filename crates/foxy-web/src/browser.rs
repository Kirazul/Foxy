//! Foxy's own browser: Microsoft Edge (on every Windows PC) with its own profile under
//! `%LOCALAPPDATA%\Foxy\browser`, started with the DevTools endpoint on 127.0.0.1 at a port the browser picks
//! itself, and reused while it runs. Never the user's own profile.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::cdp::Cdp;

/// A connection to Foxy's browser.
pub struct Browser {
    pub cdp: Arc<Cdp>,
    /// The browser process (its windows belong to it).
    pub pid: u32,
    pub profile: PathBuf,
    /// Started by this connection (false: it was already running and Foxy attached to it).
    pub launched: bool,
    /// How long attaching (or starting) took.
    pub attach_ms: u128,
}

/// Where Foxy's browser keeps its profile: `FOXY_BROWSER_PROFILE`, else `%LOCALAPPDATA%\Foxy\browser`.
pub fn profile_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("FOXY_BROWSER_PROFILE").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Foxy").join("browser")
}

/// msedge.exe: the per-machine install, else a per-user one. `FOXY_BROWSER_EXE` overrides (any Chromium).
pub fn browser_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FOXY_BROWSER_EXE").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let tail = Path::new("Microsoft").join("Edge").join("Application").join("msedge.exe");
    ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .map(|base| base.join(&tail))
        .find(|p| p.is_file())
}

/// The switches Foxy's browser starts with.
fn switches(profile: &Path) -> Vec<String> {
    vec![
        format!("--user-data-dir={}", profile.display()),
        // The browser picks a free port and writes it to DevToolsActivePort in the profile: no race, no guess.
        "--remote-debugging-port=0".into(),
        "--remote-debugging-address=127.0.0.1".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-search-engine-choice-screen".into(),
        "--hide-crash-restore-bubble".into(),
        // Foxy works next to the user: his window is often behind theirs. Without these, a hidden page's timers
        // slow to once a second and waits would crawl.
        "--disable-background-timer-throttling".into(),
        "--disable-backgrounding-occluded-windows".into(),
        "--disable-renderer-backgrounding".into(),
        "--disable-features=msEdgeSidebarV2,msUndersideButton,msEdgeShopping,EdgeCollections".into(),
        "about:blank".into(),
    ]
}

/// The DevTools address the running browser wrote into its profile, if any: ws://127.0.0.1:port/devtools/browser/id.
fn active_endpoint(profile: &Path) -> Option<String> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    path.starts_with("/devtools/browser/").then(|| format!("ws://127.0.0.1:{port}{path}"))
}

impl Browser {
    /// Attaches to Foxy's browser if it runs, else starts it (`visible`: a normal window; else it starts minimized).
    pub fn attach_or_launch(visible: bool) -> Result<Browser> {
        let started = Instant::now();
        let profile = profile_dir();
        if let Some(url) = active_endpoint(&profile)
            && let Ok(cdp) = Cdp::connect(&url)
            && let Ok(pid) = browser_pid(&cdp)
        {
            return Ok(Browser { cdp, pid, profile, launched: false, attach_ms: started.elapsed().as_millis() });
        }
        let exe = browser_exe().ok_or_else(|| anyhow!("Microsoft Edge is not installed, so Foxy has no browser of his own"))?;
        std::fs::create_dir_all(&profile).with_context(|| format!("can't create {}", profile.display()))?;
        let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
        let mut args = switches(&profile);
        if !visible {
            args.insert(0, "--start-minimized".into());
        }
        std::process::Command::new(&exe).args(&args).spawn().with_context(|| format!("can't start {}", exe.display()))?;
        // The endpoint file appears once DevTools listens (typically 300-900 ms after start).
        let deadline = Instant::now() + Duration::from_secs(20);
        let url = loop {
            if let Some(url) = active_endpoint(&profile) {
                break url;
            }
            if Instant::now() > deadline {
                bail!("Foxy's browser did not open its DevTools endpoint in time");
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        let cdp = Cdp::connect(&url)?;
        let pid = browser_pid(&cdp)?;
        Ok(Browser { cdp, pid, profile, launched: true, attach_ms: started.elapsed().as_millis() })
    }

    /// The tabs (page targets), as (target id, url, title).
    pub fn tabs(&self) -> Result<Vec<(String, String, String)>> {
        let r = self.cdp.call("Target.getTargets", json!({}), None)?;
        Ok(r["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .map(|t| (s(&t["targetId"]), s(&t["url"]), s(&t["title"])))
            .collect())
    }

    /// Opens a new tab at `url` and returns its target id.
    pub fn new_tab(&self, url: &str) -> Result<String> {
        let r = self.cdp.call("Target.createTarget", json!({ "url": url }), None)?;
        r["targetId"].as_str().map(str::to_string).ok_or_else(|| anyhow!("no tab was created"))
    }

    pub fn version(&self) -> Result<String> {
        let r = self.cdp.call("Browser.getVersion", json!({}), None)?;
        Ok(s(&r["product"]))
    }

    /// Closes the browser (all its windows).
    pub fn quit(&self) {
        let _ = self.cdp.send("Browser.close", json!({}), None);
    }
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// The browser process id, from the browser itself.
fn browser_pid(cdp: &Cdp) -> Result<u32> {
    let r = cdp.call("SystemInfo.getProcessInfo", json!({}), None)?;
    r["processInfo"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["type"] == "browser")
        .and_then(|p| p["id"].as_u64())
        .map(|p| p as u32)
        .ok_or_else(|| anyhow!("the browser did not say its process id"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_endpoint_the_browser_wrote() {
        let dir = std::env::temp_dir().join(format!("foxy-web-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(super::active_endpoint(&dir), None);
        std::fs::write(dir.join("DevToolsActivePort"), "53211\n/devtools/browser/0b1c-2d\n").unwrap();
        assert_eq!(super::active_endpoint(&dir).as_deref(), Some("ws://127.0.0.1:53211/devtools/browser/0b1c-2d"));
        std::fs::write(dir.join("DevToolsActivePort"), "x\n/evil\n").unwrap();
        assert_eq!(super::active_endpoint(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
        let args = super::switches(std::path::Path::new("C:\\p"));
        assert!(args.iter().any(|a| a == "--remote-debugging-port=0"));
        assert!(!args.iter().any(|a| a.contains("enable-automation")), "no automation banner, no bot flag");
    }
}
