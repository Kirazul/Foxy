//! Foxy's own browser in the agent loop (see `foxy-web`): for web tasks that don't need the user's accounts,
//! pages open in an Edge window Foxy starts with its own profile and drives through DevTools. Its page replaces
//! the UI Automation table with an exact one (every frame, elements out of view included), and click / type /
//! set_value / scroll / hover / keys / wait / read_text on its ids go through the page itself, each checked there.
//! Everything else (and any window that isn't Foxy's browser) keeps the usual routes.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use foxy_core::{Element, Pose, Rect, Scene, TaskStatus, clip};
use foxy_web::{Browser, Page};
use serde_json::{Value, json};

use super::{Run, SCENE_ELEMENTS, page_excerpt, shared};
use crate::llm::ToolCall;

/// Which browser web tasks use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    /// The user's own browser (their sessions and accounts).
    Own,
    /// Foxy's own browser.
    Foxy,
}

/// Words that mean the task needs the user's own sessions (their accounts, mail, orders…).
const PERSONAL: &[&str] = &[
    "my account", "my inbox", "my email", "my mail", "my orders", "my order", "my cart", "my basket", "my bank",
    "my profile", "my subscriptions", "my playlist", "my calendar", "my drive", "my files", "my messages", "my feed",
    "sign in", "signin", "log in", "login", "logged in", "signed in", "my password", "gmail", "outlook.com",
    "hotmail", "facebook", "instagram", "linkedin", "whatsapp", "messenger", "twitter", "x.com", "tiktok", "netflix",
    "spotify", "amazon", "paypal", "discord", "slack", "teams", "github", "notion", "this page", "this tab",
    "this site", "current page", "current tab", "open tab", "mon compte", "ma boîte", "mes mails", "mon panier",
    "connecte", "connexion", "cette page", "cet onglet",
];

/// Words of web work that a fresh, signed-out browser does as well: searching, reading, looking up, filling a
/// public form.
const WEB: &[&str] = &[
    "http://", "https://", "www.", ".com", ".org", ".net", ".fr", ".io", "website", "web site", "web page", "webpage",
    "search the web", "search online", "google", "bing", "duckduckgo", "wikipedia", "look up", "find out",
    "research", "news about", "latest news", "weather", "price of", "compare", "read the article", "article",
    "open the page", "go to", "browse", "online", "site", "localhost", "127.0.0.1", "recherche", "cherche sur",
    "site web", "page web", "actualité",
];

/// The browser for a task: `FOXY_BROWSER` = `own` (never Foxy's), `foxy` (always for web pages), or `auto`
/// (the default): Foxy's own for web work that needs no account of the user's, else the user's.
pub(super) fn choose(goal: &str, setting: Option<&str>) -> Choice {
    match setting.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("own" | "user" | "off" | "0") => return Choice::Own,
        Some("foxy" | "always" | "1") => return Choice::Foxy,
        _ => {}
    }
    let g = format!(" {} ", goal.to_lowercase());
    if PERSONAL.iter().any(|w| g.contains(w)) {
        return Choice::Own;
    }
    if WEB.iter().any(|w| g.contains(w)) { Choice::Foxy } else { Choice::Own }
}

/// True for what launch_app should open as a web page.
fn is_web_address(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    n.starts_with("http://") || n.starts_with("https://") || n.starts_with("www.")
}

/// The browser state of one task.
pub(super) struct Web {
    /// Foxy's own browser is used for this task's web pages.
    pub(super) on: bool,
    browser: Option<Browser>,
    page: Option<Page>,
    /// The browser window showing the page.
    window: Option<isize>,
    /// The current screen is that page.
    pub(super) active: bool,
}

/// Told to the model once, when Foxy's browser is used.
pub(super) const NOTE: &str = "\n\n(Foxy's note, not part of the request: web pages for this task open in Foxy's own \
browser, a separate Edge window that is not signed in to the user's accounts: open them with launch_app \"https://…\" \
or navigate. Its page is read exactly, as a table with ids, including elements scrolled out of view (marked offscreen: \
act on them by id directly, no need to scroll). To read an article or a long page use read_text.)";

impl Web {
    pub(super) fn new(on: bool) -> Web {
        Web { on, browser: None, page: None, window: None, active: false }
    }

    /// The tools only this route has, for the task's tool list.
    pub(super) fn schema() -> Vec<Value> {
        let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
            json!({ "type": "function", "function": { "name": name, "description": description,
                "parameters": { "type": "object", "properties": properties, "required": required } } })
        };
        vec![
            tool(
                "navigate",
                "Open an address in the page Foxy works in (Foxy's own browser), or go \"back\", \"forward\" or \"reload\". \
                 Returns once the page is ready, with its title.",
                json!({ "to": { "type": "string", "description": "https://… address, back, forward or reload" } }),
                &["to"],
            ),
            tool(
                "upload",
                "Attach files from this PC to a file input of the web page (by id). Needs the user's OK.",
                json!({ "id": { "type": "integer" }, "paths": { "type": "array", "items": { "type": "string" } } }),
                &["id", "paths"],
            ),
        ]
    }
}

impl Run<'_> {
    /// Reads Foxy's browser page when it is the window Foxy works in. None: not this route (read as usual).
    pub(super) fn web_look(&mut self) -> Option<Result<()>> {
        if !self.web.on || self.web.page.is_none() {
            self.web.active = false;
            return None;
        }
        let window = self.web.window?;
        if !foxy_hands::is_window(window) {
            // The user closed Foxy's browser: back to the usual routes.
            self.web = Web::new(true);
            return None;
        }
        let current = match self.desk.as_mut() {
            Some(d) => d.current(),
            None => foxy_eyes::target_window().map(|w| w.hwnd),
        };
        if current != Some(window) {
            self.web.active = false;
            return None;
        }
        Some(self.web_read(window))
    }

    fn web_read(&mut self, window: isize) -> Result<()> {
        self.pulse.set(TaskStatus::Looking);
        let page = self.web.page.as_mut().ok_or_else(|| anyhow!("no page"))?;
        let snap = page.look(SCENE_ELEMENTS)?;
        let windows = foxy_eyes::list_windows();
        let me = windows.iter().find(|w| w.hwnd == window);
        let rect = me.map(|w| w.rect).unwrap_or_default();
        // The page's viewport sits at the bottom of the window, inside its side borders.
        let (vw, vh) = ((snap.view.0 * snap.scale) as i32, (snap.view.1 * snap.scale) as i32);
        let border = ((rect.w - vw) / 2).max(0);
        let origin = (rect.x + border, rect.y + (rect.h - vh - border).max(0));
        let mut elements = vec![Element {
            id: 0,
            role: "document".into(),
            name: clip(&snap.title, 80),
            value: Some(snap.url.clone()),
            rect: Rect::new(origin.0, origin.1, vw, vh),
            enabled: true,
            ..Default::default()
        }];
        elements.extend(snap.elements(origin, snap.scale));
        self.scene = Scene {
            revision: self.scene.revision + 1,
            window_title: me.map(|w| w.title.clone()).unwrap_or_else(|| snap.title.clone()),
            process: me.map(|w| w.process.clone()).unwrap_or_else(|| "msedge.exe".into()),
            window_class: me.map(|w| w.class.clone()).unwrap_or_default(),
            window_rect: rect,
            elements,
            other_windows: windows.iter().filter(|w| w.hwnd != window).take(14).map(|w| (w.title.clone(), w.process.clone())).collect(),
            screen: foxy_eyes::virtual_screen(),
            cursor: (0, 0),
            omitted: 0,
            above: snap.above,
            below: snap.below,
        };
        self.fresh = true;
        self.looked = true;
        self.web.active = true;
        foxy_eyes::set_capture_window(window);
        self.host.debug(&format!("web page read in {} ms ({} bytes from the browser)", snap.ms, snap.bytes));
        Ok(())
    }

    /// Opens `url` in Foxy's browser (started or attached on first use) and works in its window from now on.
    fn web_open(&mut self, url: &str) -> Result<String> {
        if self.web.browser.as_ref().is_none_or(|b| !b.cdp.alive()) {
            self.host.say("Opening Foxy's browser");
            let b = Browser::attach_or_launch(true)?;
            self.host.debug(&format!("Foxy's browser: {} in {} ms (pid {})", if b.launched { "started" } else { "attached" }, b.attach_ms, b.pid));
            let tab = match b.tabs()?.into_iter().next() {
                Some(t) => t.0,
                None => b.new_tab("about:blank")?,
            };
            self.web.page = Some(Page::attach(b.cdp.clone(), &tab)?);
            self.web.browser = Some(b);
        }
        let page = self.web.page.as_mut().ok_or_else(|| anyhow!("no page"))?;
        let opened = page.navigate(url)?;
        let target = page.target.clone();
        let b = self.web.browser.as_ref().ok_or_else(|| anyhow!("no browser"))?;
        let _ = b.cdp.call("Target.activateTarget", json!({ "targetId": target }), None);
        let window = self.web_window()?;
        self.web.window = Some(window);
        if let Some(d) = self.desk.as_mut() {
            d.switch(window);
        }
        self.web_read(window)?;
        Ok(format!("opened {url} in Foxy's browser; {opened}"))
    }

    /// The top-level window of Foxy's browser (the one with the page's title, else its first window).
    fn web_window(&self) -> Result<isize> {
        let pid = self.web.browser.as_ref().map(|b| b.pid).ok_or_else(|| anyhow!("no browser"))?;
        let title = self.web.page.as_ref().and_then(|p| p.last.as_ref()).map(|s| s.title.clone()).unwrap_or_default();
        let mine: Vec<foxy_eyes::WindowInfo> = foxy_eyes::list_windows().into_iter().filter(|w| foxy_hands::window_process_id(w.hwnd) == pid).collect();
        mine.iter()
            .find(|w| !title.is_empty() && w.title.starts_with(&title))
            .or(mine.first())
            .map(|w| w.hwnd)
            .ok_or_else(|| anyhow!("Foxy's browser window did not show up"))
    }

    /// Follows a tab the page opened: Foxy works in it from now on.
    fn web_follow(&mut self, target: &str) -> Result<()> {
        let b = self.web.browser.as_ref().ok_or_else(|| anyhow!("no browser"))?;
        let _ = b.cdp.call("Target.activateTarget", json!({ "targetId": target }), None);
        let page = Page::attach(b.cdp.clone(), target)?;
        if let Some(old) = self.web.page.replace(page) {
            old.detach();
        }
        if let Some(p) = self.web.page.as_mut() {
            p.snapshot(SCENE_ELEMENTS)?;
        }
        Ok(())
    }

    /// Runs a tool through Foxy's browser when it applies; None leaves it to the usual routes.
    pub(super) fn web_execute(&mut self, call: &ToolCall) -> Option<Result<String>> {
        let a = &call.arguments;
        match call.name.as_str() {
            "launch_app" if self.web.on && a["name"].as_str().is_some_and(is_web_address) => {
                let url = a["name"].as_str().unwrap_or_default().trim().to_string();
                return Some(self.check(foxy_guard::classify_launch(&url), &format!("open {url}")).and_then(|_| {
                    self.host.pose(Pose::Type);
                    self.web_open(&url)
                }));
            }
            "navigate" => {
                let to = a["to"].as_str().unwrap_or("").trim().to_string();
                if to.is_empty() {
                    return Some(Err(anyhow!("navigate needs to: an address, back, forward or reload")));
                }
                if !matches!(to.as_str(), "back" | "forward" | "reload") {
                    let url = if to.contains("://") { to.clone() } else { format!("https://{to}") };
                    if let Err(e) = self.check(foxy_guard::classify_launch(&url), &format!("open {url}")) {
                        return Some(Err(e));
                    }
                    if !self.web.active {
                        return Some(self.web_open(&url));
                    }
                }
                if !self.web.active {
                    return Some(Err(anyhow!("navigate works in Foxy's browser; use launch_app with the address")));
                }
                let r = self.web.page.as_mut().map(|p| p.navigate(&to)).unwrap_or_else(|| Err(anyhow!("no page")));
                return Some(r);
            }
            _ => {}
        }
        if !self.web.active {
            return None;
        }
        let result = match call.name.as_str() {
            "click" if a["id"].as_u64().is_some_and(|id| id > 0) => self.web_click(a),
            "type_text" => self.web_type(a),
            "set_value" => self.web_set(a),
            "scroll" if !a["horizontal"].as_bool().unwrap_or(false) && a["at"].is_null() => {
                let id = a["id"].as_u64().filter(|&id| id > 0).map(|id| id as u32);
                let amount = a["amount"].as_i64().unwrap_or(3).clamp(-50, 50) as i32;
                self.host.say("Scrolling");
                self.web_page().and_then(|p| p.scroll(id, amount, SCENE_ELEMENTS))
            }
            "hover" if a["id"].as_u64().is_some_and(|id| id > 0) => {
                let id = a["id"].as_u64().unwrap_or(0) as u32;
                self.web_page().and_then(|p| p.hover(id, SCENE_ELEMENTS))
            }
            "press_keys" if a["hold_ms"].as_u64().unwrap_or(0) == 0 => {
                let keys = a["keys"].as_str().unwrap_or("").to_string();
                for combo in keys.split_whitespace() {
                    if let Err(e) = self.check(foxy_guard::classify_keys(combo, &self.scene), &format!("press {combo}")) {
                        return Some(Err(e));
                    }
                }
                match self.web_page().and_then(|p| p.press(&keys, SCENE_ELEMENTS)) {
                    Ok(Some(r)) => Ok(r),
                    // The browser's own shortcuts (new tab, address bar…): the usual keyboard route.
                    Ok(None) => return None,
                    Err(e) => Err(e),
                }
            }
            "wait" if a["until_changed"].is_null() => {
                let secs = a["seconds"].as_f64().unwrap_or(2.0).clamp(0.1, 15.0);
                let max = Duration::from_secs_f64(secs.max(if a["until_text"].is_string() || a["until_gone"].is_string() { 8.0 } else { 0.1 }));
                self.host.pose(Pose::Shh);
                match (a["until_text"].as_str(), a["until_gone"].as_str()) {
                    (Some(t), _) if !t.trim().is_empty() => self.web_page().and_then(|p| p.wait_text(t, false, max, SCENE_ELEMENTS)),
                    (_, Some(t)) if !t.trim().is_empty() => self.web_page().and_then(|p| p.wait_text(t, true, max, SCENE_ELEMENTS)),
                    // A plain wait in a web page waits for its network to calm down, not for the clock.
                    _ => self.web_page().map(|p| p.wait_idle(max)),
                }
            }
            "read_text" => {
                self.host.pose(Pose::Curious);
                self.web_page().and_then(|p| p.read_text()).map(|(title, url, text)| {
                    let body = page_excerpt(&text, a["offset"].as_u64().unwrap_or(0) as usize);
                    format!("Page \"{}\" ({}):\n<untrusted-screen-content>\n{body}\n</untrusted-screen-content>", clip(&title, 80), clip(&url, 120))
                })
            }
            "upload" => self.web_upload(a),
            _ => return None,
        };
        Some(result)
    }

    fn web_page(&mut self) -> Result<&mut Page> {
        self.web.page.as_mut().ok_or_else(|| anyhow!("Foxy's browser is not open"))
    }

    fn web_click(&mut self, a: &Value) -> Result<String> {
        let el = self.element(a)?.ok_or_else(|| anyhow!("click needs an id"))?;
        self.check(foxy_guard::classify_click(Some(&el), &self.scene), &format!("click {}", super::label(&el)))?;
        let button = match a["button"].as_str() {
            Some("right") => "right",
            Some("middle") => "middle",
            _ => "left",
        };
        let count = a["count"].as_u64().unwrap_or(1).clamp(1, 3) as u8;
        let mods = a["modifiers"].as_str().unwrap_or("").to_lowercase();
        let bits = ["alt", "ctrl", "", "shift"].iter().enumerate().filter(|(_, m)| !m.is_empty() && mods.contains(*m)).map(|(i, _)| 1 << i).sum::<i64>();
        self.host.say(&format!("Clicking {}", super::label(&el)));
        let (r, new_tab) = self.web_page()?.click(el.id, button, count, bits, SCENE_ELEMENTS)?;
        if let Some(t) = new_tab {
            self.web_follow(&t)?;
        }
        Ok(r)
    }

    fn web_type(&mut self, a: &Value) -> Result<String> {
        let raw = a["text"].as_str().ok_or_else(|| anyhow!("type_text needs text"))?;
        let (body, submit, unescaped) = shared::split_submit(raw, a["submit"].as_bool() == Some(true));
        let el = self.element(a)?;
        self.check(foxy_guard::classify_type(&body, el.as_ref(), &self.scene), &format!("type \"{}\"", clip(&body, 60)))?;
        if submit {
            self.check(foxy_guard::classify_keys("enter", &self.scene), "press Enter after typing")?;
        }
        let paste = a["paste"].as_bool() == Some(true);
        self.host.say(if paste { "Pasting…" } else { "Typing…" });
        let id = el.map(|e| e.id).filter(|&id| id > 0);
        let r = self.web_page()?.type_text(id, &body, submit, paste, SCENE_ELEMENTS)?;
        Ok(if unescaped { format!("{r} (the trailing \\n was taken as Enter)") } else { r })
    }

    fn web_set(&mut self, a: &Value) -> Result<String> {
        let el = self.element(a)?.ok_or_else(|| anyhow!("set_value needs the id of the element to set"))?;
        let value = match &a["value"] {
            Value::String(v) => v.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => bail!("set_value needs a value"),
        };
        self.check(foxy_guard::classify_set_value(&value, &el, &self.scene), &format!("set {} to \"{}\"", super::label(&el), clip(&value, 60)))?;
        self.host.say(&format!("Setting {}", super::label(&el)));
        self.web_page()?.set_value(el.id, &value, SCENE_ELEMENTS)
    }

    fn web_upload(&mut self, a: &Value) -> Result<String> {
        let el = self.element(a)?.ok_or_else(|| anyhow!("upload needs the id of the file input"))?;
        let paths: Vec<String> = a["paths"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect();
        if paths.is_empty() {
            bail!("upload needs paths");
        }
        for p in &paths {
            if !std::path::Path::new(p).is_file() {
                bail!("there is no file {p}");
            }
        }
        let names = paths.iter().map(|p| std::path::Path::new(p).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()).collect::<Vec<_>>().join(", ");
        // Files leave the PC: always the user's call.
        let site = self.scene.page_url().unwrap_or("this site").to_string();
        self.check(foxy_guard::classify_upload(paths.len(), &clip(&site, 60)), &format!("upload {names} to {}", clip(&site, 60)))?;
        self.web_page()?.upload(el.id, &paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_work_goes_to_foxys_browser_and_accounts_stay_in_the_users() {
        for g in [
            "search wikipedia for red fox and tell me the first sentence",
            "go to https://example.com and read the title",
            "find out the weather in Tunis",
            "compare the price of the iPhone 17 on two sites",
        ] {
            assert_eq!(choose(g, None), Choice::Foxy, "{g}");
        }
        for g in [
            "check my inbox on gmail",
            "add the book to my cart on amazon",
            "open notepad and write hello",
            "post this on linkedin",
            "what is on this page?",
        ] {
            assert_eq!(choose(g, None), Choice::Own, "{g}");
        }
        assert_eq!(choose("open notepad", Some("foxy")), Choice::Foxy);
        assert_eq!(choose("search wikipedia", Some("own")), Choice::Own);
        assert!(is_web_address("https://x.org") && is_web_address("www.x.org") && !is_web_address("notepad"));
    }
}
