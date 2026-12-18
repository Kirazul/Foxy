//! Listing an endpoint's models (`GET {base}/models`) for the Settings window and `foxy doctor`: the right auth
//! for the Claude API (`x-api-key`) and OpenAI-compatible endpoints (Bearer), a tiny JSON reader for both
//! response shapes, and the filtering/sorting that turns the raw list into chat and speech pick lists.

use std::time::{Duration, Instant};

use foxy_core::i18n::{Msg, t, tf};

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// The Claude API version header Foxy speaks (same as foxy-brain).
pub const ANTHROPIC_VERSION: &str = "2026-10-21";

/// What kind of API an endpoint speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The Claude API (native Messages API), detected by its host.
    Claude,
    /// Anything else: OpenAI-compatible.
    OpenAi,
}

pub fn kind(base_url: &str) -> Kind {
    if base_url.to_ascii_lowercase().contains("api.anthropic.com") { Kind::Claude } else { Kind::OpenAi }
}

/// The model-list URL. The Claude API pages its list (20 by default), so ask for all of them.
pub fn models_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    match kind(base) {
        Kind::Claude => format!("{base}/models?limit=1000"),
        Kind::OpenAi => format!("{base}/models"),
    }
}

/// An HTTP agent like the rest of Foxy's (native TLS, platform roots, Foxy's user-agent).
pub fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(foxy_core::USER_AGENT)
        .build()
        .new_agent()
}

/// Model ids at `base_url`, in the API's order, and the round trip in ms. Errors are short and never contain the
/// key.
pub fn list(base_url: &str, key: &str) -> Result<(Vec<String>, u64), String> {
    let base = base_url.trim().trim_end_matches('/');
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return Err(t(Msg::NeedHttps).into());
    }
    let t = Instant::now();
    let req = agent(Duration::from_secs(12)).get(&models_url(base));
    let req = match kind(base) {
        Kind::Claude => req.header("x-api-key", key).header("anthropic-version", ANTHROPIC_VERSION),
        Kind::OpenAi => req.header("Authorization", &format!("Bearer {key}")),
    };
    let mut resp = req.call().map_err(|e| redact(&transport_error(&e.to_string(), base), key))?;
    let ms = t.elapsed().as_millis() as u64;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().map_err(|e| redact(&transport_error(&e.to_string(), base), key))?;
    if status != 200 {
        return Err(redact(&http_error(status, &body), key));
    }
    parse_ids(&body).map(|ids| (ids, ms))
}

/// The host (and port) of a URL, for messages.
fn host(base: &str) -> &str {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest)
}

/// A one-line explanation of a request that got no HTTP answer, with what to do about it.
pub fn transport_error(e: &str, base: &str) -> String {
    let low = e.to_ascii_lowercase();
    let host = host(base);
    let local = foxy_core::providers::is_local(base);
    if low.contains("refused") || low.contains("10061") {
        if local {
            tf(Msg::NothingAnswering, &[("host", &host)])
        } else {
            tf(Msg::ConnRefused, &[("host", &host)])
        }
    } else if low.contains("timed out") || low.contains("timeout") {
        tf(Msg::ConnTimeout, &[("host", &host)])
    } else if low.contains("dns") || low.contains("resolve") || low.contains("11001") || low.contains("no such host") {
        tf(Msg::ConnNoHost, &[("host", &host)])
    } else if low.contains("certificate") || low.contains("tls") || low.contains("ssl") {
        tf(Msg::ConnTls, &[("host", &host), ("error", &short(e))])
    } else {
        short(e)
    }
}

/// Ids of the local model servers (Ollama, LM Studio) that answer on this PC now.
pub fn find_local() -> Vec<String> {
    use foxy_core::providers::{Auth, PROVIDERS};
    let found: Vec<_> = PROVIDERS
        .iter()
        .filter(|p| p.auth == Auth::Local)
        .map(|p| std::thread::spawn(move || agent(Duration::from_millis(1500)).get(&models_url(p.base)).call().is_ok().then(|| p.id.to_string())))
        .collect();
    found.into_iter().filter_map(|t| t.join().ok().flatten()).collect()
}

/// Ollama's own API root for an OpenAI-compatible base ("http://localhost:11434/v1" → "http://localhost:11434").
pub fn ollama_root(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    b.strip_suffix("/v1").unwrap_or(b).to_string()
}

/// Model names from Ollama's `GET /api/tags` (`{"models":[{"name":…}]}`).
pub fn parse_ollama_tags(body: &str) -> Option<Vec<String>> {
    let v = json::parse(body)?;
    let arr = v.get("models")?.as_array()?;
    Some(arr.iter().filter_map(|m| m.get("name").and_then(json::Json::as_str)).map(str::to_string).collect())
}

/// One line of Ollama's streamed `POST /api/pull`: Some(percent) while bytes come in, Err with its message, or
/// Ok(None) for a status line without a size.
pub fn parse_pull_line(line: &str) -> Result<Option<u8>, String> {
    let v = json::parse(line).ok_or_else(|| "?".to_string())?;
    if let Some(e) = v.get("error").and_then(json::Json::as_str) {
        return Err(e.to_string());
    }
    let num = |k: &str| match v.get(k) {
        Some(json::Json::Num(n)) => Some(*n),
        _ => None,
    };
    Ok(match (num("completed"), num("total")) {
        (Some(done), Some(total)) if total > 0.0 => Some((done / total * 100.0).clamp(0.0, 100.0) as u8),
        _ => None,
    })
}

/// The models Ollama has, or None when it isn't running.
pub fn ollama_models(root: &str) -> Option<Vec<String>> {
    let mut resp = agent(Duration::from_millis(2500)).get(&format!("{root}/api/tags")).call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    parse_ollama_tags(&resp.body_mut().read_to_string().ok()?)
}

/// Pull `model` into Ollama, reporting percent done. Long downloads are fine (no overall timeout).
pub fn ollama_pull(root: &str, model: &str, progress: &mut dyn FnMut(u8)) -> Result<(), String> {
    use std::io::BufRead;
    let body = format!("{{\"model\":\"{}\",\"stream\":true}}", model.replace(['"', '\\'], ""));
    let resp = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(foxy_core::USER_AGENT)
        .build()
        .new_agent()
        .post(&format!("{root}/api/pull"))
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
        .map_err(|e| transport_error(&e.to_string(), root))?;
    let status = resp.status().as_u16();
    let reader = std::io::BufReader::new(resp.into_body().into_reader());
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(pct) = parse_pull_line(&line)? {
            progress(pct);
        }
    }
    Ok(())
}

/// A one-line explanation of a failed /models call, with the fix when there is an obvious one.
pub fn http_error(status: u16, body: &str) -> String {
    let hint = match status {
        401 | 403 => t(Msg::HttpKeyRefused),
        402 => t(Msg::HttpNoCredit),
        404 => t(Msg::HttpNoList),
        429 => t(Msg::HttpRateLimited),
        500..=599 => t(Msg::HttpTrouble),
        _ => "",
    };
    let msg = error_message(body).filter(|m| !m.is_empty());
    match (msg, hint) {
        (Some(m), "") => short(&format!("HTTP {status}: {m}")),
        (Some(m), h) if matches!(status, 401..=403) => short(&format!("HTTP {status}: {h} ({m})")),
        (Some(m), _) => short(&format!("HTTP {status}: {m}")),
        (None, "") => format!("HTTP {status}"),
        (None, h) => format!("HTTP {status}: {h}"),
    }
}

/// The `error.message` (or `message`) of a JSON error body.
pub fn error_message(body: &str) -> Option<String> {
    let v = json::parse(body)?;
    let m = v.get("error").and_then(|e| e.get("message").or(Some(e))).or_else(|| v.get("message"))?;
    m.as_str().map(|s| s.trim().to_string())
}

/// Model ids from an OpenAI-style `{"data":[{"id":…}]}`, a Claude-style `{"data":[{"id":…,"display_name":…}]}`,
/// or a bare array of `{"id":…}`.
pub fn parse_ids(body: &str) -> Result<Vec<String>, String> {
    let v = json::parse(body).ok_or_else(|| t(Msg::ListNotJson))?;
    let arr = v.get("data").and_then(json::Json::as_array).or_else(|| v.as_array()).ok_or_else(|| t(Msg::ListUnexpected))?;
    let mut ids: Vec<String> = Vec::new();
    for m in arr {
        if let Some(id) = m.get("id").and_then(json::Json::as_str).map(str::trim)
            && !id.is_empty()
            && !ids.iter().any(|x| x == id)
        {
            ids.push(id.to_string());
        }
    }
    Ok(ids)
}

/// Words in ids of models that are not chat models.
const NOT_CHAT: &[&str] = &[
    "embed", "tts", "whisper", "transcribe", "speech", "audio", "image", "dall-e", "moderation", "rerank", "realtime",
];

fn has_any(id: &str, words: &[&str]) -> bool {
    let id = id.to_ascii_lowercase();
    words.iter().any(|w| id.contains(w))
}

/// The chat models: non-chat ones dropped; the Claude API's own order (newest first) kept, others alphabetical.
pub fn chat_models(ids: &[String], kind: Kind) -> Vec<String> {
    let mut out: Vec<String> = ids.iter().filter(|m| !has_any(m, NOT_CHAT)).cloned().collect();
    if kind == Kind::OpenAi {
        out.sort_by_key(|m| m.to_ascii_lowercase());
    }
    out
}

/// Replace the key wherever it appears.
pub fn redact(s: &str, key: &str) -> String {
    let key = key.trim();
    if key.len() >= 4 { s.replace(key, "[key]") } else { s.to_string() }
}

/// One line, at most ~110 characters.
fn short(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    if line.chars().count() > 110 { format!("{}…", line.chars().take(109).collect::<String>()) } else { line.to_string() }
}

/// A minimal JSON reader (the app crate has no serde_json): enough for model lists and error bodies.
pub mod json {
    #[derive(Clone, Debug, PartialEq)]
    pub enum Json {
        Null,
        Bool(bool),
        Num(f64),
        Str(String),
        Arr(Vec<Json>),
        Obj(Vec<(String, Json)>),
    }

    impl Json {
        pub fn get(&self, key: &str) -> Option<&Json> {
            match self {
                Json::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
                _ => None,
            }
        }
        pub fn as_str(&self) -> Option<&str> {
            match self {
                Json::Str(s) => Some(s),
                _ => None,
            }
        }
        pub fn as_array(&self) -> Option<&[Json]> {
            match self {
                Json::Arr(a) => Some(a),
                _ => None,
            }
        }
    }

    /// Parse a whole document; None if it is not valid JSON.
    pub fn parse(s: &str) -> Option<Json> {
        let mut p = Parser { b: s.as_bytes(), i: 0 };
        let v = p.value(0)?;
        p.ws();
        (p.i == p.b.len()).then_some(v)
    }

    struct Parser<'a> {
        b: &'a [u8],
        i: usize,
    }

    impl Parser<'_> {
        fn ws(&mut self) {
            while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
                self.i += 1;
            }
        }

        fn eat(&mut self, c: u8) -> bool {
            self.ws();
            let ok = self.b.get(self.i) == Some(&c);
            if ok {
                self.i += 1;
            }
            ok
        }

        fn lit(&mut self, word: &str, v: Json) -> Option<Json> {
            self.b[self.i..].starts_with(word.as_bytes()).then(|| {
                self.i += word.len();
                v
            })
        }

        fn value(&mut self, depth: usize) -> Option<Json> {
            if depth > 64 {
                return None;
            }
            self.ws();
            match *self.b.get(self.i)? {
                b'{' => {
                    self.i += 1;
                    let mut kv = Vec::new();
                    if self.eat(b'}') {
                        return Some(Json::Obj(kv));
                    }
                    loop {
                        self.ws();
                        let k = self.string()?;
                        if !self.eat(b':') {
                            return None;
                        }
                        kv.push((k, self.value(depth + 1)?));
                        if self.eat(b',') {
                            continue;
                        }
                        return self.eat(b'}').then_some(Json::Obj(kv));
                    }
                }
                b'[' => {
                    self.i += 1;
                    let mut a = Vec::new();
                    if self.eat(b']') {
                        return Some(Json::Arr(a));
                    }
                    loop {
                        a.push(self.value(depth + 1)?);
                        if self.eat(b',') {
                            continue;
                        }
                        return self.eat(b']').then_some(Json::Arr(a));
                    }
                }
                b'"' => self.string().map(Json::Str),
                b't' => self.lit("true", Json::Bool(true)),
                b'f' => self.lit("false", Json::Bool(false)),
                b'n' => self.lit("null", Json::Null),
                _ => {
                    let start = self.i;
                    while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                        self.i += 1;
                    }
                    std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok().map(Json::Num)
                }
            }
        }

        fn hex4(&mut self) -> Option<u32> {
            let h = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
            self.i += 4;
            u32::from_str_radix(h, 16).ok()
        }

        fn string(&mut self) -> Option<String> {
            if self.b.get(self.i) != Some(&b'"') {
                return None;
            }
            self.i += 1;
            let mut out: Vec<u8> = Vec::new();
            loop {
                let c = *self.b.get(self.i)?;
                self.i += 1;
                match c {
                    b'"' => return String::from_utf8(out).ok(),
                    b'\\' => {
                        let e = *self.b.get(self.i)?;
                        self.i += 1;
                        let ch = match e {
                            b'"' => '"',
                            b'\\' => '\\',
                            b'/' => '/',
                            b'b' => '\u{8}',
                            b'f' => '\u{c}',
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            b'u' => {
                                let hi = self.hex4()?;
                                let code = if (0xD800..0xDC00).contains(&hi) && self.b[self.i..].starts_with(b"\\u") {
                                    self.i += 2;
                                    let lo = self.hex4()?;
                                    0x10000 + ((hi - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF)
                                } else {
                                    hi
                                };
                                char::from_u32(code).unwrap_or('\u{FFFD}')
                            }
                            _ => return None,
                        };
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    _ => out.push(c),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn detects_the_claude_api() {
        assert_eq!(kind("https://api.anthropic.com/v1"), Kind::Claude);
        assert_eq!(kind("https://API.Anthropic.com/v1/"), Kind::Claude);
        assert_eq!(kind("https://openrouter.ai/api/v1"), Kind::OpenAi);
        assert_eq!(models_url("https://api.anthropic.com/v1/"), "https://api.anthropic.com/v1/models?limit=1000");
        assert_eq!(models_url("https://api.groq.com/openai/v1"), "https://api.groq.com/openai/v1/models");
    }

    #[test]
    fn parses_openai_and_claude_lists() {
        let openai = r#"{"object":"list","data":[{"id":"gpt-5-mini","object":"model","created":1,"owned_by":"openai"},
            {"id":"whisper-1","object":"model"},{"id":"text-embedding-3-small"}]}"#;
        assert_eq!(parse_ids(openai).unwrap(), ids(&["gpt-5-mini", "whisper-1", "text-embedding-3-small"]));
        let claude = r#"{"data":[{"type":"model","id":"claude-opus-5-5","display_name":"Claude Opus 5.5","created_at":"2026-11-01T00:00:00Z"},
            {"type":"model","id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5"}],"has_more":false,"first_id":"claude-opus-5-5","last_id":null}"#;
        assert_eq!(parse_ids(claude).unwrap(), ids(&["claude-opus-5-5", "claude-haiku-5-5"]));
        assert_eq!(parse_ids(r#"[{"id":"a"},{"id":"a"},{"id":"b"}]"#).unwrap(), ids(&["a", "b"]));
        assert!(parse_ids("<html>").is_err());
        assert!(parse_ids(r#"{"models":[]}"#).is_err());
    }

    #[test]
    fn json_reader_handles_escapes_and_nesting() {
        let v = json::parse(r#" {"a":[1,-2.5e3,true,null,{"b":"x\"y\\zé🦊"}]} "#).unwrap();
        let inner = &v.get("a").unwrap().as_array().unwrap()[4];
        assert_eq!(inner.get("b").unwrap().as_str(), Some("x\"y\\zé🦊"));
        assert!(json::parse(r#"{"a":1,}"#).is_none());
        assert!(json::parse(r#"{"a":1} x"#).is_none());
        assert!(json::parse(&"[".repeat(200)).is_none());
    }

    #[test]
    fn chat_list_filters_and_sorts() {
        let all = ids(&["whisper-large-v3-turbo", "openai/gpt-oss-120b", "llama-3.3-70b", "playai-tts", "text-embedding-3-small", "Gemma2-9b"]);
        assert_eq!(chat_models(&all, Kind::OpenAi), ids(&["Gemma2-9b", "llama-3.3-70b", "openai/gpt-oss-120b"]));
        let claude = ids(&["claude-opus-5-5", "claude-haiku-5-5", "claude-sonnet-4-5"]);
        assert_eq!(chat_models(&claude, Kind::Claude), claude, "the Claude API's newest-first order is kept");
    }

    #[test]
    fn errors_are_short_and_redacted() {
        let body = r#"{"error":{"message":"Invalid API Key sk-abc123","type":"invalid_request_error"}}"#;
        assert!(redact(&http_error(401, body), "sk-abc123").starts_with("HTTP 401: the key was refused"));
        assert!(!redact(&http_error(401, body), "sk-abc123").contains("sk-abc123"));
        assert_eq!(http_error(401, ""), "HTTP 401: the key was refused. Copy a fresh key and paste it again");
        assert_eq!(http_error(404, "not json"), "HTTP 404: this endpoint has no model list; type the model id");
        let claude = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(error_message(claude).as_deref(), Some("invalid x-api-key"));
        assert_eq!(redact("abc", "ab"), "abc", "very short keys are not replaced everywhere");
        assert!(short(&"x".repeat(300)).chars().count() <= 110);
    }

    #[test]
    fn connection_errors_say_what_to_do() {
        let e = transport_error("io: No connection could be made because the target machine actively refused it. (os error 10061)", "http://localhost:11434/v1");
        assert_eq!(e, "Nothing is answering at localhost:11434. Start the server, then press Retry.");
        assert!(transport_error("timeout: global", "https://api.x.ai/v1").starts_with("No answer from api.x.ai"));
        assert!(transport_error("dns failed: No such host is known. (os error 11001)", "https://api.typo.ai/v1").starts_with("Couldn't find api.typo.ai"));
    }

    #[test]
    fn ollama_lists_and_pull_progress() {
        assert_eq!(ollama_root("http://localhost:11434/v1/"), "http://localhost:11434");
        let tags = r#"{"models":[{"name":"qwen3:8b","size":5},{"name":"llama3.2:3b"}]}"#;
        assert_eq!(parse_ollama_tags(tags).unwrap(), vec!["qwen3:8b", "llama3.2:3b"]);
        assert_eq!(parse_ollama_tags(r#"{"models":[]}"#).unwrap(), Vec::<String>::new());
        assert!(parse_ollama_tags("nope").is_none());
        assert_eq!(parse_pull_line(r#"{"status":"pulling manifest"}"#), Ok(None));
        assert_eq!(parse_pull_line(r#"{"status":"pulling x","digest":"sha256:1","total":200,"completed":50}"#), Ok(Some(25)));
        assert_eq!(parse_pull_line(r#"{"error":"pull model manifest: file does not exist"}"#), Err("pull model manifest: file does not exist".into()));
    }
}
