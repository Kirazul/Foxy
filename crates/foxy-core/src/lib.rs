//! Shared types for every Foxy crate: geometry, the scene the model sees, and risk levels.

use serde::{Deserialize, Serialize};

/// Put in `dwExtraInfo` of every input event Foxy injects, so the takeover watcher can tell Foxy from the user.
pub const INPUT_TAG: usize = 0xF0C5_F0C5;

/// Default model endpoint (Groq, OpenAI-compatible). Override with FOXY_BASE_URL.
pub const DEFAULT_BASE_URL: &str = "https://api.groq.com/openai/v1";
/// Default agent model. Override with FOXY_MODEL.
pub const DEFAULT_MODEL: &str = "openai/gpt-oss-120b";
/// Default speech-to-text model for cloud endpoints. Override with FOXY_STT_MODEL.
pub const DEFAULT_STT_MODEL: &str = "whisper-large-v3-turbo";
/// `FOXY_STT_BASE_URL` value for Foxy's offline speech-to-text (the default when no voice endpoint or key is set).
pub const LOCAL_STT: &str = "local";

/// Where Foxy talks to a model. Read from the environment; the key is never stored by Foxy itself.
#[derive(Clone)]
pub struct ModelConfig {
    pub base_url: String,
    pub model: String,
    pub stt_model: String,
    pub api_key: String,
    /// Speech-to-text endpoint and key. [`LOCAL_STT`] (the default) transcribes on this PC with no key; otherwise
    /// any OpenAI-compatible `/audio/transcriptions` endpoint.
    pub stt_base_url: String,
    pub stt_api_key: String,
}

/// The user-agent Foxy sends on every request (some providers block generic library user-agents).
pub const USER_AGENT: &str = concat!("Foxy/", env!("CARGO_PKG_VERSION"), " (Windows)");

impl std::fmt::Debug for ModelConfig {
    // Hand-written so the key can never end up in a log or error message.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("stt_model", &self.stt_model)
            .field("api_key", &"[redacted]")
            .field("stt_base_url", &self.stt_base_url)
            .field("stt_api_key", &"[redacted]")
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
        // Voice: an explicit endpoint wins; a voice key alone means the chat endpoint; else offline on this PC.
        let (stt_base_url, stt_api_key) = match (get("FOXY_STT_BASE_URL"), get("FOXY_STT_API_KEY")) {
            (Some(url), key) => (url.trim().trim_end_matches('/').to_string(), key.unwrap_or_else(|| api_key.clone())),
            (None, Some(key)) => (base_url.clone(), key),
            (None, None) => (LOCAL_STT.to_string(), String::new()),
        };
        Some(ModelConfig {
            base_url,
            model: get("FOXY_MODEL").unwrap_or_else(|| DEFAULT_MODEL.into()),
            stt_model: get("FOXY_STT_MODEL").unwrap_or_else(|| DEFAULT_STT_MODEL.into()),
            api_key: api_key.trim().into(),
            stt_base_url,
            stt_api_key: stt_api_key.trim().into(),
        })
    }

    /// Voice is transcribed on this PC (no endpoint, no key).
    pub fn stt_is_local(&self) -> bool {
        is_local_stt(&self.stt_base_url)
    }
}

/// `FOXY_STT_BASE_URL` names Foxy's offline speech-to-text.
pub fn is_local_stt(stt_base_url: &str) -> bool {
    stt_base_url.trim().eq_ignore_ascii_case(LOCAL_STT)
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
}

impl Scene {
    pub fn element(&self, id: u32) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    /// The compact text table given to the model.
    pub fn to_text(&self) -> String {
        let mut s = String::with_capacity(64 * (self.elements.len() + 8));
        s.push_str(&format!(
            "screen {}x{} cursor=({},{})\nforeground window: \"{}\" app={} [{},{} {}x{}]\n",
            self.screen.w, self.screen.h, self.cursor.0, self.cursor.1, clip(&self.window_title, 120), self.process,
            self.window_rect.x, self.window_rect.y, self.window_rect.w, self.window_rect.h
        ));
        for e in &self.elements {
            s.push_str(&format!("#{} {}", e.id, e.role));
            if !e.name.is_empty() {
                s.push_str(&format!(" \"{}\"", clip(&e.name, 80)));
            }
            if let Some(v) = e.value.as_deref().filter(|v| !v.is_empty()) {
                s.push_str(&format!(" value=\"{}\"", if e.password { "•••".into() } else { clip(v, 90) }));
            }
            // The centre is all the model needs to click; full rectangles cost ~40% more tokens.
            let (cx, cy) = e.rect.center();
            s.push_str(&format!(" @{cx},{cy}"));
            if e.focused {
                s.push_str(" focused");
            }
            if !e.enabled {
                s.push_str(" disabled");
            }
            if e.password {
                s.push_str(" password");
            }
            s.push('\n');
        }
        if self.omitted > 0 {
            s.push_str(&format!("({} more elements not listed)\n", self.omitted));
        }
        if !self.other_windows.is_empty() {
            s.push_str("other windows: ");
            let list: Vec<String> =
                self.other_windows.iter().take(14).map(|(t, p)| format!("\"{}\" ({})", clip(t, 50), p)).collect();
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
            (e.rect.x, e.rect.y, e.rect.w, e.rect.h, e.focused, e.enabled).hash(&mut h);
        }
        h.finish()
    }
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

#[cfg(test)]
mod tests {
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
    fn fingerprint_changes_with_content() {
        let mut a = Scene::default();
        a.elements.push(Element { id: 1, role: "button".into(), name: "OK".into(), ..Default::default() });
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.elements[0].name = "Cancel".into();
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn stt_is_local_unless_a_voice_endpoint_or_key_is_set() {
        let chat = [("FOXY_API_KEY", "aqua"), ("FOXY_BASE_URL", "https://api.example.com/v1/"), ("GROQ_API_KEY", "groq")];
        let c = ModelConfig::from_lookup(lookup(&chat)).unwrap();
        assert_eq!(c.base_url, "https://api.example.com/v1");
        assert_eq!(c.api_key, "aqua");
        assert!(c.stt_is_local(), "no voice setting: offline, even with a Groq key around");
        assert_eq!(c.stt_api_key, "", "no key goes anywhere for local voice");
        assert!(!format!("{c:?}").contains("aqua") && !format!("{c:?}").contains("groq\""));

        let groq = [("GROQ_API_KEY", "groq"), ("FOXY_STT_BASE_URL", "https://api.groq.com/openai/v1/")];
        let c = ModelConfig::from_lookup(lookup(&groq)).unwrap();
        assert_eq!((c.stt_base_url.as_str(), c.stt_api_key.as_str()), ("https://api.groq.com/openai/v1", "groq"));
        assert!(!c.stt_is_local());

        let key_only = [("FOXY_API_KEY", "aqua"), ("FOXY_STT_API_KEY", "voice")];
        let c = ModelConfig::from_lookup(lookup(&key_only)).unwrap();
        assert_eq!((c.stt_base_url.as_str(), c.stt_api_key.as_str()), (DEFAULT_BASE_URL, "voice"));

        let local = [("FOXY_API_KEY", "aqua"), ("FOXY_STT_BASE_URL", " Local ")];
        assert!(ModelConfig::from_lookup(lookup(&local)).unwrap().stt_is_local());
    }
}
