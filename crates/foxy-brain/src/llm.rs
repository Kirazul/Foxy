//! A small model client. Speaks three wire protocols:
//! - OpenAI-compatible Chat Completions (Groq, OpenRouter, DeepSeek, LM Studio, llama.cpp…), the default;
//! - OpenAI's Responses API ([`responses`]), picked for api.openai.com, where reasoning and computer-use models
//!   work best (or are only available);
//! - Claude's native Messages API ([`anthropic`]), picked for api.anthropic.com.
//!
//! `FOXY_API_STYLE=chat|responses|anthropic` forces one (e.g. Responses on Azure or a gateway). The agent loop always
//! works in Chat Completions shapes; the other two modules translate on the way out and back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use foxy_core::ModelConfig;
use serde_json::{Value, json};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

mod anthropic;
mod responses;

/// One tool call requested by the model.
#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// The model's answer: text, tool calls, or both.
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub text: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    /// The assistant message to put back into the conversation.
    pub message: Value,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// The wire protocol used for one endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiStyle {
    Chat,
    Responses,
    Anthropic,
}

impl ApiStyle {
    /// `setting` (FOXY_API_STYLE) wins when it names a style; else the endpoint decides. The flag is true when the
    /// style was guessed, so the client may fall back to Chat Completions if the guess is refused.
    pub fn pick(setting: &str, base_url: &str) -> (ApiStyle, bool) {
        match setting.trim().to_ascii_lowercase().as_str() {
            "chat" | "chat_completions" | "completions" => (ApiStyle::Chat, false),
            "responses" => (ApiStyle::Responses, false),
            "anthropic" | "messages" | "claude" => (ApiStyle::Anthropic, false),
            _ if anthropic::is_anthropic(base_url) => (ApiStyle::Anthropic, true),
            _ if responses::is_openai(base_url) => (ApiStyle::Responses, true),
            _ => (ApiStyle::Chat, true),
        }
    }

    fn path(self) -> &'static str {
        match self {
            ApiStyle::Chat => "chat/completions",
            ApiStyle::Responses => "responses",
            ApiStyle::Anthropic => "messages",
        }
    }
}

/// What came back from one HTTP call.
struct Answer {
    status: u16,
    retry_after: Option<Duration>,
    text: String,
}

pub struct Client {
    agent: ureq::Agent,
    cfg: ModelConfig,
    /// Set once a guessed Responses endpoint refused a request: the rest of this client's calls use Chat.
    responses_refused: AtomicBool,
}

impl Client {
    pub fn new(cfg: ModelConfig) -> Client {
        let agent = ureq::Agent::config_builder()
            .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
            // Reasoning models can think for a while; a stop never waits for this (see `post`).
            .timeout_global(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .user_agent(foxy_core::USER_AGENT)
            .build()
            .new_agent();
        Client { agent, cfg, responses_refused: AtomicBool::new(false) }
    }

    pub fn config(&self) -> &ModelConfig {
        &self.cfg
    }

    /// The protocol the next call will use.
    pub fn style(&self) -> ApiStyle {
        match ApiStyle::pick(&self.cfg.api_style, &self.cfg.base_url) {
            (ApiStyle::Responses, true) if self.responses_refused.load(Ordering::SeqCst) => ApiStyle::Chat,
            (style, _) => style,
        }
    }

    /// One model call. Retries rate limits and server errors a few times.
    pub fn chat(&self, messages: &[Value], tools: &Value) -> Result<Reply> {
        self.chat_cancellable(messages, tools, &AtomicBool::new(false), &|_| {})
    }

    /// Like [`Client::chat`], but returns as soon as `cancel` is set, even mid-request. `notify` hears about waits
    /// (rate limits), so the user never mistakes a pause for a hang.
    pub fn chat_cancellable(
        &self,
        messages: &[Value],
        tools: &Value,
        cancel: &AtomicBool,
        notify: &dyn Fn(&str),
    ) -> Result<Reply> {
        let style = self.style();
        match self.call(style, messages, tools, cancel, notify) {
            // A guessed Responses endpoint that refuses the request (a gateway without /responses, a chat-only
            // model) gets one try with Chat Completions, as long as no Responses-only history exists yet.
            Err(e) if style == ApiStyle::Responses && self.may_fall_back(&e, messages) => {
                self.responses_refused.store(true, Ordering::SeqCst);
                self.call(ApiStyle::Chat, messages, tools, cancel, notify)
            }
            r => r,
        }
    }

    fn may_fall_back(&self, error: &anyhow::Error, messages: &[Value]) -> bool {
        let guessed = ApiStyle::pick(&self.cfg.api_style, &self.cfg.base_url).1;
        let refused = ["model error 400", "model error 404", "model error 405"].iter().any(|c| error.to_string().starts_with(c));
        guessed && refused && !messages.iter().any(|m| m.get(responses::RAW_OUTPUT).is_some())
    }

    fn call(
        &self,
        style: ApiStyle,
        messages: &[Value],
        tools: &Value,
        cancel: &AtomicBool,
        notify: &dyn Fn(&str),
    ) -> Result<Reply> {
        let url = format!("{}/{}", self.cfg.base_url, style.path());
        let mut body = match style {
            ApiStyle::Chat => self.openai_body(messages, tools),
            ApiStyle::Responses => responses::request(&self.cfg.model, messages, tools),
            ApiStyle::Anthropic => anthropic::request(&self.cfg.model, messages, tools),
        };
        let headers: Vec<(&'static str, String)> = match style {
            ApiStyle::Anthropic => vec![
                ("x-api-key", self.cfg.api_key.clone()),
                ("anthropic-version", anthropic::VERSION.into()),
                ("anthropic-beta", anthropic::BETAS.into()),
            ],
            _ => vec![("Authorization", format!("Bearer {}", self.cfg.api_key))],
        };
        let mut wait = Duration::from_millis(1500);
        for attempt in 0..5 {
            if cancel.load(Ordering::SeqCst) {
                bail!("cancelled");
            }
            let res = self.post(&url, &headers, serde_json::to_vec(&body)?, cancel)?;
            let status = res.status;
            if status == 200 {
                return match style {
                    ApiStyle::Chat => parse_reply(&res.text),
                    ApiStyle::Responses => responses::parse(&res.text),
                    ApiStyle::Anthropic => anthropic::parse(&res.text),
                };
            }
            // A model that takes no reasoning settings: send the same request without them, at once.
            if status == 400
                && style == ApiStyle::Responses
                && res.text.contains("reasoning")
                && responses::drop_reasoning(&mut body)
            {
                continue;
            }
            // 529 is Anthropic's "overloaded".
            let retryable = status == 429 || status >= 500;
            if !retryable || attempt == 4 {
                bail!("model error {status}: {}", foxy_core::clip(&redact(&res.text, &self.cfg.api_key), 300));
            }
            let pause = res.retry_after.unwrap_or(wait);
            notify(&if status == 429 {
                format!("The model's rate limit was reached; waiting {:.0} s…", pause.as_secs_f32().ceil())
            } else {
                format!("The model service had an error ({status}); retrying in {:.0} s…", pause.as_secs_f32().ceil())
            });
            let until = Instant::now() + pause;
            while Instant::now() < until {
                if cancel.load(Ordering::SeqCst) {
                    bail!("cancelled");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            wait *= 2;
        }
        unreachable!()
    }

    /// POST `body` on a helper thread and wait for it, checking `cancel` every 50 ms: a stop never waits for a
    /// slow model. A cancelled request finishes (or times out) in the background and its answer is dropped.
    fn post(&self, url: &str, headers: &[(&'static str, String)], body: Vec<u8>, cancel: &AtomicBool) -> Result<Answer> {
        let (tx, rx) = mpsc::channel();
        let agent = self.agent.clone();
        let url = url.to_string();
        let headers = headers.to_vec();
        std::thread::Builder::new()
            .name("foxy-model-call".into())
            .spawn(move || {
                let mut req = agent.post(&url).header("content-type", "application/json");
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                let answer = req.send(&body[..]).map(|mut res| {
                    let retry_after = res
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<f64>().ok())
                        .filter(|s| s.is_finite() && *s >= 0.0)
                        .map(|s| Duration::from_secs_f64(s.min(30.0)));
                    let text = res.body_mut().read_to_string().unwrap_or_default();
                    Answer { status: res.status().as_u16(), retry_after, text }
                });
                let _ = tx.send(answer);
            })
            .context("could not start the model call")?;
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(answer) => return answer.context("could not reach the model endpoint"),
                Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Ordering::SeqCst) => bail!("cancelled"),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(anyhow!("the model call stopped unexpectedly")),
            }
        }
    }

    fn openai_body(&self, messages: &[Value], tools: &Value) -> Value {
        // Another protocol's raw history (kept for replay) means nothing to Chat Completions; strict servers reject
        // unknown fields, so it is left out.
        let messages: Vec<Value> = messages
            .iter()
            .map(|m| match m.as_object() {
                Some(o) if o.contains_key(responses::RAW_OUTPUT) => {
                    let mut o = o.clone();
                    o.remove(responses::RAW_OUTPUT);
                    Value::Object(o)
                }
                _ => m.clone(),
            })
            .collect();
        let mut body = json!({
            "model": self.cfg.model,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "max_completion_tokens": 4096,
        });
        // Reasoning tokens count against provider rate limits (e.g. Groq's free tier: 8,000 tokens a minute), so
        // the default is "low"; FOXY_REASONING=medium|high trades speed for deeper thinking.
        if self.cfg.model.starts_with("openai/gpt-oss") {
            let effort = std::env::var("FOXY_REASONING").ok().filter(|v| matches!(v.as_str(), "low" | "medium" | "high"));
            body["reasoning_effort"] = json!(effort.as_deref().unwrap_or("low"));
        }
        body
    }
}

/// Never let the key appear in an error, even if a provider echoes it back.
fn redact(text: &str, key: &str) -> String {
    if key.len() >= 8 { text.replace(key, "[redacted]") } else { text.to_string() }
}

fn parse_reply(text: &str) -> Result<Reply> {
    let v: Value = serde_json::from_str(text).context("model returned invalid JSON")?;
    let msg = v["choices"][0]["message"].clone();
    if msg.is_null() {
        bail!("model returned no message: {}", foxy_core::clip(text, 300));
    }
    let mut calls = Vec::new();
    if let Some(list) = msg["tool_calls"].as_array() {
        for c in list {
            let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
            let arguments = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_unparsed": raw }));
            calls.push(ToolCall {
                id: c["id"].as_str().unwrap_or_default().to_string(),
                name: c["function"]["name"].as_str().unwrap_or_default().to_string(),
                arguments,
            });
        }
    }
    let content = msg["content"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    // Put back only the portable fields; provider-specific reasoning is not required by Chat Completions APIs.
    let mut message = json!({ "role": "assistant", "content": content.clone().unwrap_or_default() });
    if !calls.is_empty() {
        message["tool_calls"] = msg["tool_calls"].clone();
    }
    Ok(Reply {
        text: content,
        tool_calls: calls,
        message,
        prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
        completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tool_calls_and_text() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"On it","tool_calls":[
            {"id":"c1","type":"function","function":{"name":"click","arguments":"{\"id\":4}"}}]}}],
            "usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
        let r = parse_reply(body).unwrap();
        assert_eq!(r.text.as_deref(), Some("On it"));
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].name, "click");
        assert_eq!(r.tool_calls[0].arguments["id"], 4);
        assert_eq!(r.message["tool_calls"][0]["id"], "c1");
        assert_eq!(r.prompt_tokens, 10);
    }

    #[test]
    fn errors_never_contain_the_key() {
        assert_eq!(redact("bad key sk-12345678abc here", "sk-12345678abc"), "bad key [redacted] here");
    }

    #[test]
    fn picks_the_protocol() {
        assert_eq!(ApiStyle::pick("", "https://api.openai.com/v1"), (ApiStyle::Responses, true));
        assert_eq!(ApiStyle::pick("", "https://api.anthropic.com/v1"), (ApiStyle::Anthropic, true));
        assert_eq!(ApiStyle::pick("", "https://api.groq.com/openai/v1"), (ApiStyle::Chat, true));
        assert_eq!(ApiStyle::pick(" Responses ", "https://x.openai.azure.com/openai/v1"), (ApiStyle::Responses, false));
        assert_eq!(ApiStyle::pick("chat", "https://api.openai.com/v1"), (ApiStyle::Chat, false));
        assert_eq!(ApiStyle::pick("nonsense", "https://api.openai.com/v1"), (ApiStyle::Responses, true));
    }

    #[test]
    fn chat_body_leaves_out_raw_responses_history() {
        let c = Client::new(config("http://127.0.0.1:9", "chat"));
        let m = json!({ "role": "assistant", "content": "x", "responses_output": [{ "type": "reasoning" }] });
        let body = c.openai_body(&[m], &json!([]));
        assert!(body["messages"][0].get("responses_output").is_none());
        assert_eq!(body["messages"][0]["content"], "x");
    }

    #[test]
    fn falls_back_to_chat_only_for_a_guessed_endpoint_without_history() {
        let refused = anyhow!("model error 404: no such route");
        let user = [json!({ "role": "user", "content": "hi" })];
        let guessed = Client::new(config("https://api.openai.com/v1", ""));
        assert!(guessed.may_fall_back(&refused, &user));
        assert!(!guessed.may_fall_back(&anyhow!("model error 429: slow down"), &user));
        let replayed = [json!({ "role": "assistant", "content": "", "responses_output": [] })];
        assert!(!guessed.may_fall_back(&refused, &replayed), "Responses history can't move to Chat");
        assert!(!Client::new(config("https://api.openai.com/v1", "responses")).may_fall_back(&refused, &user));
        guessed.responses_refused.store(true, Ordering::SeqCst);
        assert_eq!(guessed.style(), ApiStyle::Chat);
    }

    fn config(base_url: &str, api_style: &str) -> ModelConfig {
        ModelConfig {
            base_url: base_url.into(),
            model: "gpt-5-mini".into(),
            stt_model: String::new(),
            api_key: "sk-test-not-a-real-key".into(),
            stt_base_url: String::new(),
            stt_api_key: String::new(),
            api_style: api_style.into(),
        }
    }

    /// A one-thread HTTP server for `replies.len()` requests: answers each with the next (status, body) (`None`
    /// holds the connection open without answering) and records (path, body) of every request.
    fn mock(replies: Vec<Option<(u16, &'static str)>>) -> (String, mpsc::Receiver<(String, Value)>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                tx.send((path, serde_json::from_slice(&body).unwrap())).unwrap();
                match reply {
                    Some((status, text)) => {
                        let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", text.len());
                        stream.write_all(head.as_bytes()).unwrap();
                        stream.write_all(text.as_bytes()).unwrap();
                    }
                    None => std::thread::sleep(Duration::from_secs(5)),
                }
            }
        });
        (base, rx)
    }

    const RESPONSE: &str = r#"{"status":"completed","output":[{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"done"}]}],"usage":{"input_tokens":7,"output_tokens":2}}"#;

    #[test]
    fn talks_responses_over_http() {
        let (base, seen) = mock(vec![Some((200, RESPONSE))]);
        let c = Client::new(config(&base, "responses"));
        let r = c.chat(&[json!({ "role": "user", "content": "hi" })], &json!([])).unwrap();
        assert_eq!(r.text.as_deref(), Some("done"));
        assert_eq!(r.prompt_tokens, 7);
        let (path, body) = seen.recv().unwrap();
        assert_eq!(path, "/v1/responses");
        assert_eq!(body["input"][0]["content"], "hi");
    }

    #[test]
    fn retries_without_reasoning_when_the_model_rejects_it() {
        let rejected = r#"{"error":{"message":"Unsupported parameter: 'reasoning.effort' is not supported with this model."}}"#;
        let (base, seen) = mock(vec![Some((400, rejected)), Some((200, RESPONSE))]);
        let c = Client::new(config(&base, "responses"));
        c.chat(&[json!({ "role": "user", "content": "hi" })], &json!([])).unwrap();
        assert!(seen.recv().unwrap().1.get("reasoning").is_some(), "gpt-5-mini reasons");
        assert!(seen.recv().unwrap().1.get("reasoning").is_none());
    }

    #[test]
    fn stop_does_not_wait_for_a_slow_model() {
        let (base, _seen) = mock(vec![None]);
        let c = Client::new(config(&base, "responses"));
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });
        let t = Instant::now();
        let err = c.chat_cancellable(&[json!({ "role": "user", "content": "hi" })], &json!([]), &cancel, &|_| {});
        assert_eq!(err.unwrap_err().to_string(), "cancelled");
        assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
    }

    #[test]
    fn errors_are_redacted_and_not_retried_for_client_errors() {
        let (base, _seen) = mock(vec![Some((401, r#"{"error":{"message":"Incorrect API key sk-test-not-a-real-key"}}"#))]);
        let c = Client::new(config(&base, "chat"));
        let err = c.chat(&[json!({ "role": "user", "content": "hi" })], &json!([])).unwrap_err().to_string();
        assert!(err.starts_with("model error 401") && err.contains("[redacted]") && !err.contains("sk-test"), "{err}");
    }

    #[test]
    fn bad_arguments_are_kept_not_dropped() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"c1","type":"function","function":{"name":"type_text","arguments":"not json"}}]}}]}"#;
        let r = parse_reply(body).unwrap();
        assert_eq!(r.tool_calls[0].arguments["_unparsed"], "not json");
        assert!(r.text.is_none());
    }
}
