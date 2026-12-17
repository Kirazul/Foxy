//! The model providers Foxy knows: how to reach each one, how the user connects (browser sign-in, an API key,
//! a server on this PC, or any OpenAI-compatible endpoint), what its keys look like and which models to suggest.
//!
//! Pure data and string checks, shared by the Settings / welcome windows (foxy-face) and the app (sign-in,
//! model probes). Facts checked on 2026-12-17; see the links next to each entry.

use crate::i18n::{Msg, t};

/// How the user connects a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auth {
    /// Sign in through the browser (OAuth PKCE with a loopback redirect); pasting a key works too.
    Browser,
    /// Paste an API key from the provider's site.
    Key,
    /// A server on this PC; no key.
    Local,
    /// Any OpenAI-compatible endpoint: URL, optional key, optional API style.
    Custom,
}

/// Where a provider is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Recommended,
    More,
    Local,
    Custom,
}

impl Group {
    /// The heading in the provider list, in the interface language.
    pub fn title(self) -> &'static str {
        t(match self {
            Group::Recommended => Msg::GroupRecommended,
            Group::More => Msg::GroupMore,
            Group::Local => Msg::GroupLocal,
            Group::Custom => Msg::GroupCustom,
        })
    }
}

/// What a provider's keys look like, to recognise one on the clipboard while the user fetches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyShape {
    /// One of these must start the key ("" = no prefix).
    pub prefixes: &'static [&'static str],
    /// None of these may start it (another provider's keys).
    pub not: &'static [&'static str],
    pub min: usize,
    pub max: usize,
}

impl KeyShape {
    /// True when `s` (trimmed) looks like one of this provider's keys: right prefix, right length, and only the
    /// characters keys use (letters, digits, `-`, `_`, `.`).
    pub fn matches(&self, s: &str) -> bool {
        let s = s.trim();
        let charset = s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        charset
            && (self.min..=self.max).contains(&s.len())
            && self.prefixes.iter().any(|p| s.starts_with(p))
            && !self.not.iter().any(|p| s.starts_with(p))
    }
}

/// A suggested model: its id and the name people know it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
}

const fn m(id: &'static str, name: &'static str) -> Model {
    Model { id, name }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Provider {
    /// Stable id.
    pub id: &'static str,
    /// The environment variable that keeps this provider's key (`FOXY_KEY_<ID>`), so switching providers keeps
    /// every key.
    pub var: &'static str,
    pub name: &'static str,
    /// One or two letters for the badge.
    pub mark: &'static str,
    /// Badge colour (0xRRGGBB), brand-ish.
    pub color: u32,
    pub group: Group,
    pub auth: Auth,
    /// The endpoint ("" for Custom).
    pub base: &'static str,
    /// Where to get a key, or where to download a local server.
    pub page: &'static str,
    pub key: Option<KeyShape>,
    /// Suggested models, best default first. Matched against the endpoint's own list.
    pub models: &'static [Model],
    /// The key sent to a local server, which ignores it (Foxy's config always needs one).
    pub local_key: &'static str,
    /// What the user types or sees in the key field ("sk-ant-…").
    pub key_hint: &'static str,
}

impl Provider {
    /// The one-line hint under the name in the provider list, in the interface language.
    pub fn hint(&self) -> &'static str {
        t(match self.auth {
            Auth::Browser => Msg::HintBrowser,
            Auth::Key => Msg::HintKey,
            Auth::Local => Msg::HintLocal,
            Auth::Custom => Msg::HintCustom,
        })
    }

    /// The name to show: the brand name, or "Custom endpoint" in the interface language.
    pub fn display_name(&self) -> &'static str {
        if self.is_custom() { t(Msg::CustomEndpoint) } else { self.name }
    }

    /// [`Provider::key_hint`] for people: key prefixes stay as they are, a description is translated.
    pub fn key_hint_text(&self) -> &'static str {
        if self.id == "mistral" { t(Msg::KeyHintMistral) } else { self.key_hint }
    }

    pub fn is_custom(&self) -> bool {
        self.auth == Auth::Custom
    }

    /// The model to start with before the endpoint's list is known.
    pub fn default_model(&self) -> &'static str {
        self.models.first().map_or("", |m| m.id)
    }
}

const ANTHROPIC_KEY: KeyShape = KeyShape { prefixes: &["sk-ant-api"], not: &[], min: 90, max: 140 };
const OPENAI_KEY: KeyShape =
    KeyShape { prefixes: &["sk-"], not: &["sk-ant-", "sk-or-", "sk-admin-"], min: 40, max: 260 };

/// Every provider, in list order. The last one is Custom.
pub const PROVIDERS: &[Provider] = &[
    // https://platform.claude.com/docs/en/about-claude/models/overview · keys: https://platform.claude.com/keys/api-keys
    Provider {
        id: "anthropic",
        var: "FOXY_KEY_ANTHROPIC",
        name: "Anthropic Claude",
        mark: "A",
        color: 0xD97757,
        group: Group::Recommended,
        auth: Auth::Key,
        base: "https://api.anthropic.com/v1",
        page: "https://platform.claude.com/keys/api-keys",
        key: Some(ANTHROPIC_KEY),
        models: &[
            m("claude-opus-5-5", "Claude Opus 5.5"),
            m("claude-sonnet-5-5", "Claude Sonnet 5.5"),
            m("claude-haiku-5-5", "Claude Haiku 5.5"),
            m("claude-fable-5-2", "Claude Fable 5.2"),
        ],
        local_key: "",
        key_hint: "sk-ant-…",
    },
    // https://developers.openai.com/api/docs/models · keys: https://platform.openai.com/api-keys
    Provider {
        id: "openai",
        var: "FOXY_KEY_OPENAI",
        name: "OpenAI",
        mark: "O",
        color: 0x10A37F,
        group: Group::Recommended,
        auth: Auth::Key,
        base: "https://api.openai.com/v1",
        page: "https://platform.openai.com/api-keys",
        key: Some(OPENAI_KEY),
        models: &[
            m("gpt-6.2-sol", "GPT-6.2 Sol"),
            m("gpt-6.3-astra", "GPT-6.3 Astra"),
            m("gpt-6.1-terra", "GPT-6.1 Terra"),
            m("gpt-6-luna", "GPT-6 Luna"),
        ],
        local_key: "",
        key_hint: "sk-proj-…",
    },
    // OpenAI-compatible endpoint: https://aistudio.google.com/docs/openai · keys: https://aistudio.google.com/apikey
    // (classic keys start with AIza; keys made since May 2026 start with AQ.)
    Provider {
        id: "gemini",
        var: "FOXY_KEY_GEMINI",
        name: "Google Gemini",
        mark: "G",
        color: 0x4285F4,
        group: Group::Recommended,
        auth: Auth::Key,
        base: "https://generativelanguage.googleapis.com/v1beta/openai",
        page: "https://aistudio.google.com/apikey",
        key: Some(KeyShape { prefixes: &["AIza", "AQ."], not: &[], min: 30, max: 220 }),
        models: &[
            m("gemini-4-carbon", "Gemini 4 Carbon"),
            m("gemini-4-neon", "Gemini 4 Neon"),
            m("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
            m("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
        ],
        local_key: "",
        key_hint: "AIza…",
    },
    // OAuth PKCE, no app registration, localhost callbacks on any port:
    // https://openrouter.ai/docs/guides/overview/auth/oauth · keys: https://openrouter.ai/keys
    Provider {
        id: "openrouter",
        var: "FOXY_KEY_OPENROUTER",
        name: "OpenRouter",
        mark: "OR",
        color: 0x6467F2,
        group: Group::Recommended,
        auth: Auth::Browser,
        base: "https://openrouter.ai/api/v1",
        page: "https://openrouter.ai/keys",
        key: Some(KeyShape { prefixes: &["sk-or-v1-"], not: &[], min: 73, max: 73 }),
        models: &[
            m("anthropic/claude-opus-5.5", "Claude Opus 5.5"),
            m("anthropic/claude-sonnet-5.5", "Claude Sonnet 5.5"),
            m("openai/gpt-6.2-sol", "GPT-6.2 Sol"),
            m("google/gemini-4-carbon", "Gemini 4 Carbon"),
        ],
        local_key: "",
        key_hint: "sk-or-v1-…",
    },
    // https://console.groq.com/docs/models · keys: https://console.groq.com/keys
    Provider {
        id: "groq",
        var: "FOXY_KEY_GROQ",
        name: "Groq",
        mark: "Gq",
        color: 0xF55036,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.groq.com/openai/v1",
        page: "https://console.groq.com/keys",
        key: Some(KeyShape { prefixes: &["gsk_"], not: &[], min: 40, max: 90 }),
        models: &[
            m("openai/gpt-oss-120b", "GPT-OSS 120B"),
            m("openai/gpt-oss-20b", "GPT-OSS 20B"),
            m("llama-3.3-70b-versatile", "Llama 3.3 70B"),
        ],
        local_key: "",
        key_hint: "gsk_…",
    },
    // https://docs.mistral.ai · keys: https://console.mistral.ai/api-keys (keys have no prefix: 32 letters/digits)
    Provider {
        id: "mistral",
        var: "FOXY_KEY_MISTRAL",
        name: "Mistral",
        mark: "M",
        color: 0xFA520F,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.mistral.ai/v1",
        page: "https://console.mistral.ai/api-keys",
        key: Some(KeyShape { prefixes: &[""], not: &["sk-", "gsk_", "xai-", "AIza", "hf_"], min: 32, max: 32 }),
        models: &[
            m("mistral-large-latest", "Mistral Large"),
            m("mistral-medium-latest", "Mistral Medium"),
            m("mistral-small-latest", "Mistral Small"),
        ],
        local_key: "",
        key_hint: "32 letters and digits",
    },
    // https://api-docs.deepseek.com · keys: https://platform.deepseek.com/api_keys
    Provider {
        id: "deepseek",
        var: "FOXY_KEY_DEEPSEEK",
        name: "DeepSeek",
        mark: "DS",
        color: 0x4D6BFE,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.deepseek.com",
        page: "https://platform.deepseek.com/api_keys",
        key: Some(KeyShape { prefixes: &["sk-"], not: &["sk-ant-", "sk-or-", "sk-proj-"], min: 30, max: 80 }),
        models: &[m("deepseek-v4-pro", "DeepSeek V4 Pro"), m("deepseek-flash", "DeepSeek Flash"), m("deepseek-chat", "DeepSeek Chat")],
        local_key: "",
        key_hint: "sk-…",
    },
    // https://docs.grok.com/docs/models · keys: https://console.x.ai/team/default/api-keys
    Provider {
        id: "xai",
        var: "FOXY_KEY_XAI",
        name: "xAI Grok",
        mark: "x",
        color: 0x1A1A1A,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.x.ai/v1",
        page: "https://console.x.ai/team/default/api-keys",
        key: Some(KeyShape { prefixes: &["xai-"], not: &[], min: 40, max: 140 }),
        models: &[m("grok-4.7", "Grok 4.7")],
        local_key: "",
        key_hint: "xai-…",
    },
    // https://huggingface.co/docs/inference-providers · tokens: https://huggingface.co/settings/tokens
    Provider {
        id: "huggingface",
        var: "FOXY_KEY_HUGGINGFACE",
        name: "Hugging Face",
        mark: "HF",
        color: 0xFFB000,
        group: Group::More,
        auth: Auth::Key,
        base: "https://router.huggingface.co/v1",
        page: "https://huggingface.co/settings/tokens",
        key: Some(KeyShape { prefixes: &["hf_"], not: &[], min: 30, max: 80 }),
        models: &[m("openai/gpt-oss-120b", "GPT-OSS 120B")],
        local_key: "",
        key_hint: "hf_…",
    },
    // https://docs.together.ai/docs/openai-api-compatibility · keys: https://api.together.ai/settings/api-keys
    Provider {
        id: "together",
        var: "FOXY_KEY_TOGETHER",
        name: "Together AI",
        mark: "T",
        color: 0x0F6FFF,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.together.ai/v1",
        page: "https://api.together.ai/settings/api-keys",
        key: Some(KeyShape { prefixes: &["tgp_", ""], not: &["sk-", "gsk_", "xai-", "AIza", "hf_"], min: 40, max: 100 }),
        models: &[m("MiniMaxAI/MiniMax-M3.1-Flash", "MiniMax M3.1 Flash")],
        local_key: "",
        key_hint: "tgp_…",
    },
    // https://docs.fireworks.ai/getting-started/quickstart · keys: https://app.fireworks.ai/settings/users/api-keys
    Provider {
        id: "fireworks",
        var: "FOXY_KEY_FIREWORKS",
        name: "Fireworks AI",
        mark: "F",
        color: 0x6720FF,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.fireworks.ai/inference/v1",
        page: "https://app.fireworks.ai/settings/users/api-keys",
        key: Some(KeyShape { prefixes: &["fw_"], not: &[], min: 20, max: 100 }),
        models: &[m("accounts/fireworks/models/kimi-k3", "Kimi K3"), m("accounts/fireworks/models/glm-5p3-flash", "GLM 5.3 Flash")],
        local_key: "",
        key_hint: "fw_…",
    },
    // https://inference-docs.cerebras.ai/models/overview · keys: https://cloud.cerebras.ai (API Keys)
    Provider {
        id: "cerebras",
        var: "FOXY_KEY_CEREBRAS",
        name: "Cerebras",
        mark: "C",
        color: 0xF15A29,
        group: Group::More,
        auth: Auth::Key,
        base: "https://api.cerebras.ai/v1",
        page: "https://cloud.cerebras.ai/platform/",
        key: Some(KeyShape { prefixes: &["csk-"], not: &[], min: 30, max: 100 }),
        models: &[m("gpt-oss-120b", "GPT-OSS 120B"), m("qwen-3.8-27b", "Qwen 3.8 27B")],
        local_key: "",
        key_hint: "csk-…",
    },
    // https://docs.ollama.com/api/openai-compatibility
    Provider {
        id: "ollama",
        var: "FOXY_KEY_OLLAMA",
        name: "Ollama",
        mark: "Ol",
        color: 0x2B2B2B,
        group: Group::Local,
        auth: Auth::Local,
        base: "http://localhost:11434/v1",
        page: "https://ollama.com/download",
        key: None,
        models: &[],
        local_key: "ollama",
        key_hint: "",
    },
    // https://lmstudio.ai/docs/developer/openai-compat
    Provider {
        id: "lmstudio",
        var: "FOXY_KEY_LMSTUDIO",
        name: "LM Studio",
        mark: "LM",
        color: 0x4F46E5,
        group: Group::Local,
        auth: Auth::Local,
        base: "http://localhost:1234/v1",
        page: "https://lmstudio.ai/download",
        key: None,
        models: &[],
        local_key: "lm-studio",
        key_hint: "",
    },
    Provider {
        id: "custom",
        var: "FOXY_KEY_CUSTOM",
        name: "Custom endpoint",
        mark: "{}",
        color: 0x8F8D86,
        group: Group::Custom,
        auth: Auth::Custom,
        base: "",
        page: "",
        key: None,
        models: &[],
        // Endpoints without auth still need some key in Foxy's config.
        local_key: "none",
        key_hint: "",
    },
];

/// Index of Custom in [`PROVIDERS`].
pub const CUSTOM: usize = PROVIDERS.len() - 1;

/// The API styles a Custom endpoint can speak (FOXY_API_STYLE; "" = pick from the URL, shown as
/// [`Msg::StyleAuto`] in the interface language).
pub const STYLES: [(&str, &str); 4] = [("", "Auto"), ("chat", "Chat"), ("responses", "Responses"), ("anthropic", "Anthropic")];

pub fn by_id(id: &str) -> Option<usize> {
    PROVIDERS.iter().position(|p| p.id.eq_ignore_ascii_case(id.trim()))
}

/// `host[:port]` of a URL, lower-case, with `localhost` and `127.0.0.1` treated alike.
fn host_port(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let hp = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let hp = hp.rsplit_once('@').map_or(hp.as_str(), |(_, h)| h).to_string();
    hp.replacen("127.0.0.1", "localhost", 1).replacen("[::1]", "localhost", 1)
}

/// Which provider a saved base URL belongs to: the one with the same host (and port), else Custom. This is how
/// settings saved before the provider list existed find their provider again.
pub fn detect(base_url: &str) -> usize {
    let hp = host_port(base_url);
    if hp.is_empty() {
        return CUSTOM;
    }
    let alias = |h: &str| match h {
        "api.together.xyz" => "api.together.ai".to_string(),
        "api.grok.com" => "api.x.ai".to_string(),
        h => h.to_string(),
    };
    let hp = alias(&hp);
    PROVIDERS[..CUSTOM].iter().position(|p| alias(&host_port(p.base)) == hp).unwrap_or(CUSTOM)
}

/// A URL on this PC (no key needed, plain http is fine).
pub fn is_local(url: &str) -> bool {
    let hp = host_port(url);
    hp == "localhost" || hp.starts_with("localhost:")
}

/// A key for display: dots and its last four characters ("••••a1b2"); never more.
pub fn mask(key: &str) -> String {
    let k: Vec<char> = key.trim().chars().collect();
    if k.len() <= 8 {
        return "••••".into();
    }
    format!("••••{}", k[k.len() - 4..].iter().collect::<String>())
}

/// The name people know a model by: from the catalog when listed (with or without a `models/` or
/// `provider/` prefix), "Claude Opus 5.5" for Claude-style ids, else the id itself.
pub fn friendly(id: &str) -> String {
    let bare = id.trim().trim_start_matches("models/");
    for p in PROVIDERS {
        if let Some(m) = p.models.iter().find(|m| m.id.eq_ignore_ascii_case(bare)) {
            return m.name.to_string();
        }
    }
    let tail = bare.rsplit('/').next().unwrap_or(bare);
    if let Some(rest) = tail.strip_prefix("claude-") {
        // claude-opus-5-5 / claude-opus-5.5 / claude-opus-5-5-20261101 → Claude Opus 5.5
        let mut parts = rest.split('-');
        if let Some(family) = parts.next().filter(|f| f.chars().all(|c| c.is_ascii_alphabetic()) && !f.is_empty()) {
            let nums: Vec<&str> = parts.take_while(|n| n.len() <= 4 && n.split('.').all(|x| x.chars().all(|c| c.is_ascii_digit()) && !x.is_empty())).collect();
            if !nums.is_empty() {
                let mut f = family.chars();
                let cap = f.next().map(|c| c.to_ascii_uppercase().to_string() + f.as_str()).unwrap_or_default();
                return format!("Claude {cap} {}", nums.join("."));
            }
        }
    }
    bare.to_string()
}

/// True when two model ids name the same model (`models/` prefixes and case ignored).
pub fn same_model(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim().trim_start_matches("models/").to_ascii_lowercase();
    n(a) == n(b)
}

/// The best default from an endpoint's model list: the first suggested model it has, else its first model.
pub fn pick_default(p: &Provider, listed: &[String]) -> Option<String> {
    p.models
        .iter()
        .find_map(|m| listed.iter().find(|l| same_model(l, m.id)))
        .or_else(|| listed.first())
        .cloned()
}

/// The endpoint's models with the suggested ones first (in the catalog's order), then the rest as listed.
pub fn rank(p: &Provider, listed: &[String]) -> Vec<String> {
    let mut out: Vec<String> =
        p.models.iter().filter_map(|m| listed.iter().find(|l| same_model(l, m.id))).cloned().collect();
    let rest: Vec<String> = listed.iter().filter(|l| !out.contains(l)).cloned().collect();
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(id: &str) -> usize {
        by_id(id).unwrap()
    }

    #[test]
    fn the_catalog_is_well_formed() {
        assert_eq!(PROVIDERS[CUSTOM].id, "custom");
        for (i, p) in PROVIDERS.iter().enumerate() {
            assert_eq!(by_id(p.id), Some(i));
            assert_eq!(p.var, format!("FOXY_KEY_{}", p.id.to_ascii_uppercase()));
            assert!(!p.mark.is_empty() && p.mark.chars().count() <= 2, "{}", p.id);
            match p.auth {
                Auth::Custom => assert!(p.base.is_empty()),
                Auth::Local => assert!(is_local(p.base) && !p.local_key.is_empty()),
                Auth::Key | Auth::Browser => {
                    assert!(p.base.starts_with("https://") && p.page.starts_with("https://") && p.key.is_some(), "{}", p.id);
                    assert!(!p.models.is_empty(), "{}", p.id);
                }
            }
        }
        assert_eq!(PROVIDERS[0].default_model(), "claude-opus-5-5");
        assert_eq!(PROVIDERS[idx("openrouter")].var, "FOXY_KEY_OPENROUTER");
        // Recommended first, then more, then local, then custom.
        let order: Vec<Group> = PROVIDERS.iter().map(|p| p.group).collect();
        let mut sorted = order.clone();
        sorted.sort_by_key(|g| *g as u8);
        assert_eq!(order, sorted);
    }

    #[test]
    fn providers_are_found_from_saved_urls() {
        assert_eq!(detect("https://api.anthropic.com/v1"), idx("anthropic"));
        assert_eq!(detect("https://API.Anthropic.com/v1/"), idx("anthropic"));
        assert_eq!(detect("https://api.openai.com/v1"), idx("openai"));
        assert_eq!(detect("https://api.groq.com/openai/v1"), idx("groq"));
        assert_eq!(detect("https://openrouter.ai/api/v1"), idx("openrouter"));
        assert_eq!(detect("https://generativelanguage.googleapis.com/v1beta/openai/"), idx("gemini"));
        assert_eq!(detect("https://api.together.xyz/v1"), idx("together"));
        assert_eq!(detect("http://127.0.0.1:11434/v1"), idx("ollama"));
        assert_eq!(detect("http://localhost:1234/v1"), idx("lmstudio"));
        assert_eq!(detect("http://localhost:8080/v1"), CUSTOM, "another local port is a custom endpoint");
        assert_eq!(detect("https://api.aquadevs.com/v1"), CUSTOM);
        assert_eq!(detect(""), CUSTOM);
        assert!(is_local("http://[::1]:8000/v1") && is_local("http://localhost/v1") && !is_local("https://localhost.evil.com"));
    }

    #[test]
    fn keys_are_recognised_by_shape() {
        let shape = |id: &str| PROVIDERS[idx(id)].key.unwrap();
        let ant = format!("sk-ant-api03-{}AA", "x".repeat(93));
        assert!(shape("anthropic").matches(&ant));
        assert!(shape("anthropic").matches(&format!("  {ant}\r\n")), "copied with whitespace");
        assert!(!shape("openai").matches(&ant), "an Anthropic key is not an OpenAI key");
        let or = format!("sk-or-v1-{}", "a1".repeat(32));
        assert!(shape("openrouter").matches(&or));
        assert!(!shape("openai").matches(&or));
        assert!(shape("openai").matches(&format!("sk-proj-{}", "Ab9_".repeat(30))));
        assert!(!shape("openai").matches("sk-admin-0123456789012345678901234567890123456789"), "admin keys are refused");
        assert!(shape("gemini").matches(&format!("AIza{}", "B".repeat(35))));
        assert!(shape("groq").matches(&format!("gsk_{}", "q".repeat(52))));
        assert!(shape("mistral").matches(&"a1B2".repeat(8)));
        assert!(!shape("mistral").matches("hello world this is not a key!!"));
        assert!(!shape("groq").matches("gsk_short"));
        assert!(!shape("groq").matches(&format!("gsk_{} with spaces", "q".repeat(52))));
        assert!(!shape("anthropic").matches("Here is my text about sk-ant-api03 keys"));
    }

    #[test]
    fn masking_shows_only_the_last_four() {
        let k = format!("sk-ant-api03-{}wxyz", "s".repeat(80));
        let m = mask(&k);
        assert_eq!(m, "••••wxyz");
        assert!(!m.contains("sk-ant"));
        assert_eq!(mask("short"), "••••");
        assert_eq!(mask(""), "••••");
    }

    #[test]
    fn model_names_and_defaults() {
        assert_eq!(friendly("claude-opus-5-5"), "Claude Opus 5.5");
        assert_eq!(friendly("claude-sonnet-4-5-20250929"), "Claude Sonnet 4.5");
        assert_eq!(friendly("anthropic/claude-haiku-5.5"), "Claude Haiku 5.5");
        assert_eq!(friendly("models/gemini-4-carbon"), "Gemini 4 Carbon");
        assert_eq!(friendly("llama3.2:3b"), "llama3.2:3b");
        let ant = &PROVIDERS[0];
        let listed: Vec<String> = ["claude-haiku-5-5", "claude-opus-5-5", "claude-3-haiku"].map(String::from).to_vec();
        assert_eq!(pick_default(ant, &listed).as_deref(), Some("claude-opus-5-5"));
        assert_eq!(rank(ant, &listed), vec!["claude-opus-5-5", "claude-haiku-5-5", "claude-3-haiku"]);
        let gem = &PROVIDERS[idx("gemini")];
        let listed: Vec<String> = ["models/gemini-x", "models/gemini-4-neon"].map(String::from).to_vec();
        assert_eq!(pick_default(gem, &listed).as_deref(), Some("models/gemini-4-neon"));
        let ollama = &PROVIDERS[idx("ollama")];
        assert_eq!(pick_default(ollama, &["llama3.2".into()]).as_deref(), Some("llama3.2"));
        assert_eq!(pick_default(ollama, &[]), None);
    }
}
