//! Shared types for every Foxy crate: geometry, the scene the model sees, and risk levels.

use serde::{Deserialize, Serialize};

pub mod ghost;
pub mod i18n;
pub mod presence;
pub mod status;
pub mod providers;

pub use status::{ControlPhase, ControlView, TaskStatus, UserWait};

/// Put in `dwExtraInfo` of every input event Foxy injects, so the takeover watcher can tell Foxy from the user.
pub const INPUT_TAG: usize = 0xF0C5_F0C5;

/// Default model endpoint (Groq, OpenAI-compatible). Override with FOXY_BASE_URL.
pub const DEFAULT_BASE_URL: &str = "https://api.groq.com/openai/v1";
/// Default agent model. Override with FOXY_MODEL.
pub const DEFAULT_MODEL: &str = "openai/gpt-oss-120b";

/// Where Foxy talks to a model. Read from the environment; the key is never stored by Foxy itself.
#[derive(Clone)]
pub struct ModelConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    /// Which wire protocol to speak (FOXY_API_STYLE): "chat", "responses", "anthropic", or "" to pick from the
    /// endpoint (see foxy-brain).
    pub api_style: String,
}

/// The user-agent Foxy sends on every request (some providers block generic library user-agents).
pub const USER_AGENT: &str = concat!("Foxy/", env!("CARGO_PKG_VERSION"), " (Windows)");

impl std::fmt::Debug for ModelConfig {
    // Hand-written so the key can never end up in a log or error message.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &"[redacted]")
            .field("api_style", &self.api_style)
            .finish()
    }
}

impl ModelConfig {
    /// FOXY_API_KEY, else GROQ_API_KEY, else OPENAI_API_KEY. `lookup` lets the app add a fallback source (the
    /// user's saved environment in the registry), so a key saved with `setx` works without a new shell.
    pub fn from_env() -> Option<ModelConfig> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<ModelConfig> {
        let get = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
        let api_key = get("FOXY_API_KEY").or_else(|| get("GROQ_API_KEY")).or_else(|| get("OPENAI_API_KEY"))?;
        let base_url: String =
            get("FOXY_BASE_URL").unwrap_or_else(|| DEFAULT_BASE_URL.into()).trim_end_matches('/').into();
        Some(ModelConfig {
            base_url,
            model: get("FOXY_MODEL").unwrap_or_else(|| DEFAULT_MODEL.into()),
            api_key: api_key.trim().into(),
            api_style: get("FOXY_API_STYLE").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default(),
        })
    }
}

/// A rectangle in physical screen pixels (virtual-desktop coordinates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.y + o.h && o.y < self.y + self.h
    }
    pub fn inflate(&self, d: i32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2 * d, self.h + 2 * d)
    }
}

/// One thing on screen the model can talk about.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Element {
    /// Short id shown to the model, stable while the element exists.
    pub id: u32,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub rect: Rect,
    pub enabled: bool,
    pub focused: bool,
    pub password: bool,
    pub automation_id: String,
    /// UIA RuntimeId joined with '.', used to re-find the element.
    pub runtime_id: String,
    /// Checkbox, switch or toggle button state: Some(true) on, Some(false) off (None: not a toggle, or mixed).
    pub checked: Option<bool>,
    /// A drop-down, menu or tree node that is open right now.
    pub expanded: bool,
    /// The selected tab, list item or radio button.
    pub selected: bool,
    /// Current position of a slider, progress bar or seek bar.
    pub level: Option<Level>,
    /// No area on screen (e.g. YouTube's volume slider before hovering): it can't be clicked, but its value can be
    /// read and set.
    pub hidden: bool,
    /// Scrolled out of view (web pages read through the browser): no point to click, but actions by id still
    /// reach it (it is scrolled into view first).
    #[serde(default)]
    pub offscreen: bool,
}

/// A range value: where a slider or progress bar is between its minimum and maximum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub value: f64,
    pub min: f64,
    pub max: f64,
}

/// What the model sees: the foreground window as a compact element table.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Scene {
    pub revision: u64,
    pub window_title: String,
    pub process: String,
    pub window_class: String,
    pub window_rect: Rect,
    pub elements: Vec<Element>,
    /// Other visible top-level windows: (title, process).
    pub other_windows: Vec<(String, String)>,
    pub screen: Rect,
    pub cursor: (i32, i32),
    /// Elements that were not listed because of the size budget.
    pub omitted: usize,
    /// Elements scrolled out of view above and below the window (web pages, long lists): scrolling shows them.
    pub above: usize,
    pub below: usize,
    /// About the web page in front, when Foxy reads it through the browser: what it is made with and what to do
    /// differently (a virtualized list, still loading, a canvas app, a CAPTCHA or sign-in to hand to the user…).
    #[serde(default)]
    pub page_notes: Vec<String>,
}

impl Scene {
    pub fn element(&self, id: u32) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    /// The address of the web page in front, when the window is a browser (the visible document's URL).
    pub fn page_url(&self) -> Option<&str> {
        self.elements
            .iter()
            .filter(|e| e.role == "document" && !e.hidden)
            .filter(|e| e.value.as_deref().is_some_and(|v| v.starts_with("http")))
            .max_by_key(|e| e.rect.w as i64 * e.rect.h as i64)
            .and_then(|e| e.value.as_deref())
    }

    /// The compact text table given to the model.
    pub fn to_text(&self) -> String {
        let mut s = String::with_capacity(64 * (self.elements.len() + 8));
        s.push_str(&format!(
            "screen {}x{} cursor=({},{})\n{}\n",
            self.screen.w, self.screen.h, self.cursor.0, self.cursor.1, self.window_line()
        ));
        let page = self.page_origin();
        for e in &self.elements {
            s.push_str(&self.element_line(e, page));
            s.push('\n');
        }
        s.push_str(&self.footer());
        s
    }

    /// The window line of the table: title, app and where it is.
    pub fn window_line(&self) -> String {
        format!(
            "foreground window: \"{}\" app={} [{},{} {}x{}]",
            clip(&self.window_title, 120), self.process, self.window_rect.x, self.window_rect.y, self.window_rect.w, self.window_rect.h
        )
    }

    /// The site of the page in front (for shortening link targets in [`Scene::element_line`]).
    pub fn page_origin(&self) -> Option<&str> {
        self.page_url().map(origin)
    }

    /// One element as a line of the table: `#id role "name" value="…" @x,y flags`.
    pub fn element_line(&self, e: &Element, page: Option<&str>) -> String {
        let mut s = format!("#{} {}", e.id, e.role);
        if !e.name.is_empty() {
            s.push_str(&format!(" \"{}\"", clip(&e.name, 80)));
        }
        if let Some(v) = e.value.as_deref().filter(|v| !v.is_empty()) {
            let v = if e.password {
                "•••".into()
            } else if e.role == "link" {
                clip(&short_url(v, page), 70)
            } else {
                clip(v, 90)
            };
            s.push_str(&format!(" value=\"{v}\""));
        }
        if let Some(l) = e.level {
            s.push_str(&format!(" level={}[{}..{}]", num(l.value), num(l.min), num(l.max)));
        }
        if e.hidden {
            s.push_str(" hidden");
        } else if e.offscreen {
            s.push_str(" offscreen");
        } else {
            // The centre is all the model needs to click; full rectangles cost ~40% more tokens.
            let (cx, cy) = e.rect.center();
            s.push_str(&format!(" @{cx},{cy}"));
        }
        for (on, flag) in [
            (e.checked == Some(true), " on"),
            (e.checked == Some(false), " off"),
            (e.expanded, " expanded"),
            (e.selected, " selected"),
            (e.focused, " focused"),
            (!e.enabled, " disabled"),
            (e.password, " password"),
        ] {
            if on {
                s.push_str(flag);
            }
        }
        s
    }

    /// The lines after the elements: what was left out, what is scrolled away, the other windows.
    pub fn footer(&self) -> String {
        let mut s = String::new();
        // What Foxy noticed about the web page (framework, lazy lists, sign-in, CAPTCHA…). In the footer so a
        // screen sent as its changes still carries them when they change.
        if !self.page_notes.is_empty() {
            s.push_str(&format!("page: {}\n", self.page_notes.join("; ")));
        }
        if self.omitted > 0 {
            s.push_str(&format!("({} more elements not listed)\n", self.omitted));
        }
        if self.above + self.below > 0 {
            s.push_str(&format!(
                "(scrolled out of view: {} elements above, {} below; scroll to reach them)\n",
                self.above, self.below
            ));
        }
        if !self.other_windows.is_empty() {
            s.push_str("other windows: ");
            let list: Vec<String> =
                self.other_windows.iter().take(10).map(|(t, p)| format!("\"{}\" ({})", clip(t, 40), p)).collect();
            s.push_str(&list.join(", "));
            s.push('\n');
        }
        s
    }

    /// A cheap fingerprint of what is on screen, used to tell whether the UI has settled.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.window_title.hash(&mut h);
        for e in &self.elements {
            e.role.hash(&mut h);
            e.name.hash(&mut h);
            e.value.hash(&mut h);
            e.level.map(|l| l.value.to_bits()).hash(&mut h);
            (e.checked, e.expanded, e.selected).hash(&mut h);
            (e.rect.x, e.rect.y, e.rect.w, e.rect.h, e.focused, e.enabled, e.offscreen).hash(&mut h);
        }
        h.finish()
    }
}

/// A number without useless decimals: 40, 2.5, 0.33.
fn num(v: f64) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r.fract() == 0.0 { format!("{r:.0}") } else { format!("{r}") }
}

/// `https://www.example.com/a?b` -> `www.example.com`: the part of a URL that names the site.
fn origin(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// A link target as short as it can be while staying unambiguous: no scheme, and only the path when it is on
/// the page's own site.
fn short_url(url: &str, page_origin: Option<&str>) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    if let Some(o) = page_origin
        && let Some(path) = rest.strip_prefix(o)
        && (path.is_empty() || path.starts_with(['/', '?', '#']))
    {
        return if path.is_empty() { "/".into() } else { path.into() };
    }
    rest.strip_prefix("www.").unwrap_or(rest).to_string()
}

/// Cut a string to at most `n` characters, adding an ellipsis.
pub fn clip(s: &str, n: usize) -> String {
    let s = s.replace(['\n', '\r', '\t'], " ");
    if s.chars().count() <= n { s } else { s.chars().take(n.saturating_sub(1)).collect::<String>() + "…" }
}

/// How dangerous an action is. Decided in code by `foxy-guard`, never by the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Risk {
    Safe,
    Notice,
    Approve,
    Blocked,
}

/// Foxy's mood, shown as a pose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pose {
    Peek,
    Curious,
    Think,
    Type,
    Ask,
    Happy,
    Puzzled,
    Shh,
    Bye,
}

/// Foxy hides his own windows only while Foxy himself captures the screen, so the agent never sees (or clicks)
/// Foxy, while the user's own screenshots and recordings still show him.
///
/// The UI registers a hook that hides or shows its windows; screen capture holds a [`capture_shield::Shield`]
/// for as long as it reads the screen. Nested or concurrent captures share one raise.
pub mod capture_shield {
    use std::sync::{Mutex, OnceLock};

    static HOOK: OnceLock<fn(bool)> = OnceLock::new();
    static DEPTH: Mutex<u32> = Mutex::new(0);

    /// Set once by the UI: `hook(true)` hides Foxy's windows from capture (and waits until that applies),
    /// `hook(false)` shows them again.
    pub fn register(hook: fn(bool)) {
        let _ = HOOK.set(hook);
    }

    /// Hides Foxy's windows from capture until dropped.
    #[must_use]
    pub struct Shield(());

    pub fn raise() -> Shield {
        if let Some(hook) = HOOK.get() {
            let mut depth = DEPTH.lock().unwrap_or_else(|e| e.into_inner());
            if *depth == 0 {
                hook(true);
            }
            *depth += 1;
        }
        Shield(())
    }

    impl Drop for Shield {
        fn drop(&mut self) {
            if let Some(hook) = HOOK.get() {
                let mut depth = DEPTH.lock().unwrap_or_else(|e| e.into_inner());
                *depth = depth.saturating_sub(1);
                if *depth == 0 {
                    hook(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn capture_shield_hides_once_for_nested_captures() {
        use std::sync::atomic::{AtomicI32, Ordering};
        static CALLS: AtomicI32 = AtomicI32::new(0);
        static HIDDEN: AtomicI32 = AtomicI32::new(0);
        fn hook(on: bool) {
            CALLS.fetch_add(1, Ordering::SeqCst);
            HIDDEN.store(on as i32, Ordering::SeqCst);
        }
        capture_shield::register(hook);
        {
            let _a = capture_shield::raise();
            assert_eq!(HIDDEN.load(Ordering::SeqCst), 1);
            {
                let _b = capture_shield::raise();
            }
            assert_eq!(HIDDEN.load(Ordering::SeqCst), 1, "still hidden while the outer capture runs");
        }
        assert_eq!(HIDDEN.load(Ordering::SeqCst), 0, "shown again after the last capture");
        assert_eq!(CALLS.load(Ordering::SeqCst), 2, "one hide and one show");
    }

    use super::*;

    #[test]
    fn clip_keeps_short_and_cuts_long() {
        assert_eq!(clip("abc", 5), "abc");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("a\nb", 5), "a b");
    }

    #[test]
    fn rect_math() {
        let r = Rect::new(10, 10, 20, 20);
        assert_eq!(r.center(), (20, 20));
        assert!(r.contains(10, 10) && !r.contains(30, 30));
        assert!(r.intersects(&Rect::new(25, 25, 10, 10)));
        assert!(!r.intersects(&Rect::new(30, 30, 5, 5)));
    }

    #[test]
    fn scene_text_masks_passwords() {
        let mut s = Scene::default();
        s.elements.push(Element {
            id: 1,
            role: "edit".into(),
            name: "Password".into(),
            value: Some("hunter2".into()),
            password: true,
            enabled: true,
            ..Default::default()
        });
        let t = s.to_text();
        assert!(t.contains("•••") && !t.contains("hunter2"));
    }

    #[test]
    fn scene_text_shows_states_levels_and_hidden_elements() {
        let mut s = Scene::default();
        let el = |id: u32, role: &str, name: &str| Element {
            id,
            role: role.into(),
            name: name.into(),
            enabled: true,
            rect: Rect::new(0, 0, 10, 10),
            ..Default::default()
        };
        s.elements.push(Element {
            value: Some("40% volume".into()),
            level: Some(Level { value: 40.0, min: 0.0, max: 100.0 }),
            hidden: true,
            ..el(1, "slider", "Volume")
        });
        s.elements.push(Element { checked: Some(true), ..el(2, "checkbox", "Autoplay") });
        s.elements.push(Element { expanded: true, ..el(3, "combobox", "Language") });
        s.elements.push(Element { selected: true, checked: Some(false), ..el(4, "tabitem", "Home") });
        s.below = 12;
        let t = s.to_text();
        assert!(t.contains("#1 slider \"Volume\" value=\"40% volume\" level=40[0..100] hidden\n"), "{t}");
        assert!(t.contains("#2 checkbox \"Autoplay\" @5,5 on\n"));
        assert!(t.contains("#3 combobox \"Language\" @5,5 expanded\n"));
        assert!(t.contains("#4 tabitem \"Home\" @5,5 off selected\n"));
        assert!(t.contains("0 elements above, 12 below"));
    }

    #[test]
    fn link_targets_are_shortened_against_the_page() {
        let mut s = Scene::default();
        s.elements.push(Element {
            id: 1,
            role: "document".into(),
            value: Some("https://www.youtube.com/watch?v=abc".into()),
            rect: Rect::new(0, 0, 100, 100),
            ..Default::default()
        });
        let link = |id: u32, url: &str| Element {
            id,
            role: "link".into(),
            name: "x".into(),
            value: Some(url.into()),
            ..Default::default()
        };
        s.elements.push(link(2, "https://www.youtube.com/watch?v=xyz"));
        s.elements.push(link(3, "https://www.google.com/search?q=a"));
        s.elements.push(link(4, "https://www.youtube.com.evil.example/"));
        assert_eq!(s.page_url(), Some("https://www.youtube.com/watch?v=abc"));
        let t = s.to_text();
        assert!(t.contains("#2 link \"x\" value=\"/watch?v=xyz\""), "{t}");
        assert!(t.contains("#3 link \"x\" value=\"google.com/search?q=a\""));
        assert!(t.contains("#4 link \"x\" value=\"youtube.com.evil.example/\""), "other sites keep their host");
        assert_eq!(num(2.0), "2");
        assert_eq!(num(0.333), "0.33");
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let mut a = Scene::default();
        a.elements.push(Element { id: 1, role: "button".into(), name: "OK".into(), ..Default::default() });
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.elements[0].name = "Cancel".into();
        assert_ne!(a.fingerprint(), b.fingerprint());
        let mut c = a.clone();
        c.elements[0].checked = Some(true);
        assert_ne!(a.fingerprint(), c.fingerprint(), "a toggle flipping is a change");
    }

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn model_config_reads_the_chat_key_and_hides_it() {
        let chat = [("FOXY_API_KEY", "aqua"), ("FOXY_BASE_URL", "https://api.example.com/v1/"), ("GROQ_API_KEY", "groq")];
        let c = ModelConfig::from_lookup(lookup(&chat)).unwrap();
        assert_eq!(c.base_url, "https://api.example.com/v1");
        assert_eq!(c.api_key, "aqua", "FOXY_API_KEY wins over GROQ_API_KEY");
        assert_eq!(c.model, DEFAULT_MODEL);
        assert!(!format!("{c:?}").contains("aqua"));
        let groq = ModelConfig::from_lookup(lookup(&[("GROQ_API_KEY", " groq ")])).unwrap();
        assert_eq!((groq.base_url.as_str(), groq.api_key.as_str()), (DEFAULT_BASE_URL, "groq"));
        assert!(ModelConfig::from_lookup(lookup(&[("FOXY_API_KEY", "  ")])).is_none());
    }
}
