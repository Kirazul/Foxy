//! A small model client. Speaks three wire protocols:
//! - OpenAI-compatible Chat Completions (Groq, OpenRouter, DeepSeek, LM Studio, llama.cpp…), the default;
//! - OpenAI's Responses API ([`responses`]), picked for api.openai.com, where reasoning and computer-use models
//!   work best (or are only available);
//! - Claude's native Messages API ([`anthropic`]), picked for api.anthropic.com.
//!
//! `FOXY_API_STYLE=chat|responses|anthropic` forces one (e.g. Responses on Azure or a gateway). The agent loop always
//! works in Chat Completions shapes; the other two modules translate on the way out and back.

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use foxy_core::ModelConfig;
use serde_json::{Value, json};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub(crate) mod anthropic;
mod responses;
pub(crate) mod stream;

/// One tool call requested by the model.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Where the time of one model call went, in milliseconds from the start of the call.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// The answer's first byte (headers of a stream, or the whole body otherwise).
    pub first_byte_ms: u64,
    /// The first complete tool call (0 if none).
    pub first_tool_ms: u64,
    /// The whole call, retries included.
    pub total_ms: u64,
    /// Attempts made (1 = no retry).
    pub attempts: u32,
    /// The answer was streamed.
    pub streamed: bool,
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
    /// Input tokens read from the provider's prompt cache (part of `prompt_tokens`).
    pub cached_tokens: u64,
    /// Input tokens written to the provider's prompt cache (part of `prompt_tokens`; Claude bills them at 1.25x, or
    /// 2x for the 1-hour entries counted in `cache_write_1h_tokens`).
    pub cache_write_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub timing: Timing,
    /// The stream broke after some tool calls were handed out: this reply holds what arrived complete.
    pub cut_short: bool,
}

/// Something the model said or did while its answer is still arriving.
pub enum Event<'a> {
    /// The model service answered and the reply is starting (the request is no longer queued or in transit).
    Started,
    /// More of its summarized reasoning, while it thinks.
    Thought(&'a str),
    /// More of its visible text.
    Text(&'a str),
    /// A complete tool call, handed out once, in order, before the call returns.
    Tool(&'a ToolCall),
    /// The call failed and is tried again in `seconds` (rate limit, server error, a stalled answer).
    Retry { seconds: u32, why: String },
}

/// Per-call options.
#[derive(Clone, Copy, Debug, Default)]
pub struct Opts {
    /// Thinking effort for this call, over FOXY_REASONING ("low" for a greeting, say). None: the setting.
    pub effort: Option<&'static str>,
    /// A one-word classification: no thinking, no tools, a few output tokens (the interjection check must answer
    /// while the task holds, well under a second or two).
    pub quick: bool,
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
            "chat" | "completions" | "chat_completions" => (ApiStyle::Chat, false),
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

    /// Answers are streamed (Messages and Chat Completions); the Responses adapter waits for the whole answer.
    fn streams(self) -> bool {
        self != ApiStyle::Responses
    }
}

/// How often a waiting model call checks for a stop.
const POLL: Duration = Duration::from_millis(10);

/// Hard limits of one model call: nothing about a model call may wait longer than these.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Connecting to the endpoint.
    pub connect: Duration,
    /// No byte at all for this long while an answer is still due (first byte included): the call is stalled.
    pub idle: Duration,
    /// One attempt, from sending to the last byte.
    pub attempt: Duration,
    /// Attempts per call (the first one and the retries).
    pub attempts: u32,
    /// Waiting between retries, all together.
    pub retry_budget: Duration,
    /// The whole call, retries included: no retry starts after this.
    pub total: Duration,
    /// The longest single wait a provider's retry-after may ask for.
    pub retry_max: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            connect: Duration::from_secs(10),
            // Streams send their headers and pings at once; a quiet connection this long is dead.
            idle: Duration::from_secs(25),
            attempt: Duration::from_secs(120),
            attempts: 4,
            retry_budget: Duration::from_secs(45),
            retry_max: Duration::from_secs(20),
            total: Duration::from_secs(150),
        }
    }
}

/// What the helper thread hands over while it reads one HTTP answer.
enum Wire {
    /// Status line and headers. `sse`: the body is a stream of server-sent events.
    Head { status: u16, retry_after: Option<Duration>, sse: bool },
    /// One line of an event stream.
    Line(String),
    /// The whole body (not a stream, or an error).
    Body(String),
    /// The stream ended (or broke).
    End(Option<String>),
    /// The request failed before any answer.
    Failed(String),
}

/// How one attempt ended, when it didn't produce a reply.
enum Attempt {
    /// An HTTP error status, with the body and the provider's retry-after.
    Status(u16, String, Option<Duration>),
    /// Nothing usable came back (network error, stall, a broken stream before any tool call).
    Broken(String),
}

pub struct Client {
    agent: ureq::Agent,
    cfg: ModelConfig,
    /// Set once a guessed Responses endpoint refused a request: the rest of this client's calls use Chat.
    responses_refused: AtomicBool,
    limits: Limits,
}

impl Client {
    pub fn new(cfg: ModelConfig) -> Client {
        Client::with_limits(cfg, Limits::default())
    }

    /// A client with its own time limits (tests use short ones).
    pub fn with_limits(cfg: ModelConfig, limits: Limits) -> Client {
        let agent = ureq::Agent::config_builder()
            .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
            .timeout_connect(Some(limits.connect))
            // A transport read that waits much longer than this is a dead connection (the caller gave up already).
            .timeout_per_read(Some(limits.idle + Duration::from_secs(30)))
            .timeout_global(Some(limits.attempt + Duration::from_secs(15)))
            .http_status_as_error(false)
            .user_agent(foxy_core::USER_AGENT)
            .build()
            .new_agent();
        Client { agent, cfg, responses_refused: AtomicBool::new(false), limits }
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
    pub fn chat_cancellable(&self, messages: &[Value], tools: &Value, cancel: &AtomicBool, notify: &dyn Fn(&str)) -> Result<Reply> {
        self.stream(messages, tools, Opts::default(), cancel, &mut |e| {
            if let Event::Retry { seconds, why } = e {
                notify(&format!("{why}; trying again in {seconds} s…"));
            }
        })
    }

    /// One model call that reports its answer while it arrives: text as it is written and each tool call the
    /// moment it is complete (`on`), so the caller can start acting before the model has finished. Every tool call
    /// of the returned reply was handed to `on` exactly once, in order. Bounded in time (see [`Limits`]); returns
    /// at once when `cancel` is set.
    pub fn stream(&self, messages: &[Value], tools: &Value, opts: Opts, cancel: &AtomicBool, on: &mut dyn FnMut(Event)) -> Result<Reply> {
        let style = self.style();
        match self.call(style, messages, tools, opts, cancel, on) {
            // A guessed Responses endpoint that refuses the request (a gateway without /responses, a chat-only
            // model) gets one try with Chat Completions, as long as no Responses-only history exists yet.
            Err(e) if style == ApiStyle::Responses && self.may_fall_back(&e, messages) => {
                self.responses_refused.store(true, Ordering::SeqCst);
                self.call(ApiStyle::Chat, messages, tools, opts, cancel, on)
            }
            r => r,
        }
    }

    fn may_fall_back(&self, error: &anyhow::Error, messages: &[Value]) -> bool {
        let guessed = ApiStyle::pick(&self.cfg.api_style, &self.cfg.base_url).1;
        let refused = ["model error 400", "model error 404", "model error 405"].iter().any(|c| error.to_string().starts_with(c));
        guessed && refused && !messages.iter().any(|m| m.get(responses::RAW_OUTPUT).is_some())
    }

    fn body(&self, style: ApiStyle, messages: &[Value], tools: &Value, opts: Opts) -> Value {
        let mut body = match style {
            ApiStyle::Chat => self.openai_body(messages, tools, opts.effort),
            ApiStyle::Responses => responses::request(&self.cfg.model, messages, tools),
            ApiStyle::Anthropic if opts.quick => anthropic::quick(&self.cfg.model, messages),
            ApiStyle::Anthropic => anthropic::request_with(&self.cfg.model, messages, tools, opts.effort),
        };
        if opts.quick && style != ApiStyle::Anthropic {
            body["max_tokens"] = json!(16);
        }
        if style.streams() {
            body["stream"] = json!(true);
        }
        body
    }

    fn call(&self, style: ApiStyle, messages: &[Value], tools: &Value, opts: Opts, cancel: &AtomicBool, on: &mut dyn FnMut(Event)) -> Result<Reply> {
        let started = Instant::now();
        let url = format!("{}/{}", self.cfg.base_url, style.path());
        let mut body = self.body(style, messages, tools, opts);
        dump_request(&body);
        let headers: Vec<(&'static str, String)> = match style {
            ApiStyle::Anthropic => vec![
                ("x-api-key", self.cfg.api_key.clone()),
                ("anthropic-version", anthropic::VERSION.into()),
                ("anthropic-beta", anthropic::BETAS.into()),
            ],
            _ => vec![("Authorization", format!("Bearer {}", self.cfg.api_key))],
        };
        let mut wait = Duration::from_millis(1000);
        let mut waited = Duration::ZERO;
        for attempt in 1..=self.limits.attempts {
            if cancel.load(Ordering::SeqCst) {
                bail!("cancelled");
            }
            let failure = match self.attempt(style, &url, &headers, &body, started, cancel, on)? {
                Ok(mut reply) => {
                    reply.timing.total_ms = started.elapsed().as_millis() as u64;
                    reply.timing.attempts = attempt;
                    return Ok(reply);
                }
                Err(f) => f,
            };
            let (retryable, retry_after, why) = match &failure {
                // A model that takes no reasoning settings: send the same request without them, at once.
                Attempt::Status(400, text, _) if style == ApiStyle::Responses && text.contains("reasoning") && responses::drop_reasoning(&mut body) => {
                    continue;
                }
                // 529 is Anthropic's "overloaded".
                Attempt::Status(status, _, after) => (*status == 429 || *status >= 500, *after, if *status == 429 { "The model's rate limit was reached".to_string() } else { format!("The model service had an error ({status})") }),
                Attempt::Broken(why) => (true, None, why.clone()),
            };
            let pause = retry_after.unwrap_or(wait).min(self.limits.retry_max);
            if !retryable || attempt == self.limits.attempts || waited + pause > self.limits.retry_budget || started.elapsed() + pause > self.limits.total {
                return Err(match failure {
                    Attempt::Status(status, text, _) => anyhow!("model error {status}: {}", foxy_core::clip(&redact(&text, &self.cfg.api_key), 300)),
                    Attempt::Broken(why) => anyhow!("{why}"),
                });
            }
            on(Event::Retry { seconds: pause.as_secs_f32().ceil() as u32, why });
            let until = Instant::now() + pause;
            while Instant::now() < until {
                if cancel.load(Ordering::SeqCst) {
                    bail!("cancelled");
                }
                std::thread::sleep(POLL);
            }
            waited += pause;
            wait *= 2;
        }
        unreachable!()
    }

    /// One HTTP attempt. Ok(Err) when it failed in a way that may be retried (nothing was handed out yet).
    #[allow(clippy::too_many_arguments)]
    fn attempt(
        &self,
        style: ApiStyle,
        url: &str,
        headers: &[(&'static str, String)],
        body: &Value,
        started: Instant,
        cancel: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) -> Result<std::result::Result<Reply, Attempt>> {
        let sent = Instant::now();
        let rx = self.send(url, headers, serde_json::to_vec(body)?)?;
        let mut last = Instant::now();
        let mut claude = stream::Claude::default();
        let mut chat = stream::Chat::default();
        let mut head: Option<(u16, Option<Duration>, bool)> = None;
        let mut timing = Timing::default();
        let mut handed = 0usize;
        let ms = |t: Instant| t.duration_since(started).as_millis() as u64;
        loop {
            // A stop or a steer ends the call at once, also while the answer streams in: what already ran is kept
            // (its calls are in the conversation), the rest is dropped. The helper thread closes the connection
            // when it next hears from the server.
            if cancel.load(Ordering::SeqCst) {
                if handed > 0 {
                    return self.cut_short(style, &claude, &chat, timing).map(Ok);
                }
                bail!("cancelled");
            }
            let msg = match rx.recv_timeout(POLL) {
                Ok(m) => {
                    last = Instant::now();
                    m
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::SeqCst) {
                        continue;
                    }
                    let stalled = last.elapsed() > self.limits.idle;
                    let too_long = sent.elapsed() > self.limits.attempt;
                    if !stalled && !too_long {
                        continue;
                    }
                    let why = if stalled { format!("The model sent nothing for {} s", self.limits.idle.as_secs()) } else { format!("The model took over {} s", self.limits.attempt.as_secs()) };
                    if handed == 0 {
                        return Ok(Err(Attempt::Broken(why)));
                    }
                    return self.cut_short(style, &claude, &chat, timing).map(Ok);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => Wire::End(Some("the model call stopped unexpectedly".into())),
            };
            match msg {
                Wire::Failed(e) => return Ok(Err(Attempt::Broken(format!("could not reach the model endpoint: {e}")))),
                Wire::Head { status, retry_after, sse } => {
                    timing.first_byte_ms = ms(Instant::now());
                    timing.streamed = sse;
                    head = Some((status, retry_after, sse));
                    if status == 200 {
                        on(Event::Started);
                    }
                }
                Wire::Body(text) => {
                    let (status, retry_after, _) = head.unwrap_or((0, None, false));
                    if status != 200 {
                        return Ok(Err(Attempt::Status(status, text, retry_after)));
                    }
                    let mut reply = match style {
                        ApiStyle::Chat => parse_reply(&text)?,
                        ApiStyle::Responses => responses::parse(&text)?,
                        ApiStyle::Anthropic => anthropic::parse(&text)?,
                    };
                    for c in &reply.tool_calls {
                        if timing.first_tool_ms == 0 {
                            timing.first_tool_ms = ms(Instant::now()).max(1); // 0 means "none yet"
                        }
                        on(Event::Tool(c));
                    }
                    reply.timing = timing;
                    return Ok(Ok(reply));
                }
                Wire::Line(line) => {
                    let Some(data) = stream::data(&line) else { continue };
                    let pieces = if style == ApiStyle::Anthropic { claude.feed(data) } else { chat.feed(data) };
                    for p in pieces {
                        match p {
                            stream::Piece::Text(t) => on(Event::Text(&t)),
                            stream::Piece::Thought(t) => on(Event::Thought(&t)),
                            stream::Piece::Tool(c) => {
                                if timing.first_tool_ms == 0 {
                                    timing.first_tool_ms = ms(Instant::now()).max(1); // 0 means "none yet"
                                }
                                handed += 1;
                                on(Event::Tool(&c));
                            }
                            stream::Piece::Error(e) if handed == 0 => return Ok(Err(Attempt::Broken(format!("The model service had an error ({e})")))),
                            stream::Piece::Error(_) => return self.cut_short(style, &claude, &chat, timing).map(Ok),
                        }
                    }
                }
                Wire::End(error) => {
                    let complete = if style == ApiStyle::Anthropic { claude.done } else { chat.done || error.is_none() };
                    if !complete || error.is_some() {
                        if handed == 0 {
                            return Ok(Err(Attempt::Broken(error.unwrap_or_else(|| "the model's answer broke off".into()))));
                        }
                        return self.cut_short(style, &claude, &chat, timing).map(Ok);
                    }
                    let mut reply = self.finish(style, &claude, &chat)?;
                    // Calls the stream never completed one by one (a provider that sends them whole at the end).
                    for c in reply.tool_calls.iter().skip(handed) {
                        on(Event::Tool(c));
                    }
                    reply.timing = timing;
                    return Ok(Ok(reply));
                }
            }
        }
    }

    fn finish(&self, style: ApiStyle, claude: &stream::Claude, chat: &stream::Chat) -> Result<Reply> {
        if style == ApiStyle::Anthropic { anthropic::parse(&claude.message().to_string()) } else { parse_reply(&chat.message().to_string()) }
    }

    /// The part of a broken stream that arrived complete, after tool calls were already handed out (they ran, so
    /// the conversation must record them).
    fn cut_short(&self, style: ApiStyle, claude: &stream::Claude, chat: &stream::Chat, timing: Timing) -> Result<Reply> {
        let mut reply = self.finish(style, claude, chat)?;
        reply.cut_short = true;
        reply.timing = timing;
        Ok(reply)
    }

    /// POSTs `body` on a helper thread, which reads the answer (line by line for an event stream) into the returned
    /// channel. The caller polls it with its own stall and cancel checks: a stop never waits for a slow model, and
    /// a cancelled request finishes (or times out) in the background with its answer dropped.
    fn send(&self, url: &str, headers: &[(&'static str, String)], body: Vec<u8>) -> Result<mpsc::Receiver<Wire>> {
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
                let mut res = match req.send(&body[..]) {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = tx.send(Wire::Failed(e.to_string()));
                        return;
                    }
                };
                let status = res.status().as_u16();
                let retry_after = res
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|s| s.is_finite() && *s >= 0.0)
                    .map(|s| Duration::from_secs_f64(s.min(60.0)));
                let sse = status == 200
                    && res.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains("text/event-stream"));
                if tx.send(Wire::Head { status, retry_after, sse }).is_err() {
                    return;
                }
                if !sse {
                    let text = res.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().unwrap_or_default();
                    let _ = tx.send(Wire::Body(text));
                    return;
                }
                let reader = BufReader::new(res.body_mut().with_config().limit(256 * 1024 * 1024).reader());
                for line in reader.lines() {
                    match line {
                        Ok(l) => {
                            if tx.send(Wire::Line(l)).is_err() {
                                return; // the caller gave up (cancelled or stalled)
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Wire::End(Some(format!("the model's answer broke off: {e}"))));
                            return;
                        }
                    }
                }
                let _ = tx.send(Wire::End(None));
            })
            .context("could not start the model call")?;
        Ok(rx)
    }

    fn openai_body(&self, messages: &[Value], tools: &Value, effort: Option<&str>) -> Value {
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
            let setting = std::env::var("FOXY_REASONING").ok().filter(|v| matches!(v.as_str(), "low" | "medium" | "high"));
            body["reasoning_effort"] = json!(effort.or(setting.as_deref()).unwrap_or("low"));
        }
        body
    }
}

/// Never let the key appear in an error, even if a provider echoes it back.
fn redact(text: &str, key: &str) -> String {
    if key.len() >= 8 { text.replace(key, "[redacted]") } else { text.to_string() }
}

pub(crate) fn parse_reply(text: &str) -> Result<Reply> {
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
        cached_tokens: v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
        ..Default::default()
    })
}

/// With `FOXY_DUMP_REQUESTS=<folder>`, every request body is written there (one JSON file per call, no key: the
/// key travels in a header), to see exactly what the model is sent and where its tokens go.
fn dump_request(body: &Value) {
    let Some(dir) = std::env::var_os("FOXY_DUMP_REQUESTS").filter(|d| !d.is_empty()) else { return };
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros()).unwrap_or(0);
    let _ = std::fs::write(dir.join(format!("{at}.json")), serde_json::to_vec_pretty(body).unwrap_or_default());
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
        let body = c.openai_body(&[m], &json!([]), None);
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
            api_key: "sk-test-not-a-real-key".into(),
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

    /// A one-thread HTTP server that answers each request with raw chunks written after a delay (ms), then closes.
    fn mock_raw(replies: Vec<Vec<(u64, String)>>) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for chunks in replies {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                for (delay, text) in chunks {
                    std::thread::sleep(Duration::from_millis(delay));
                    if stream.write_all(text.as_bytes()).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
            }
        });
        base
    }

    const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";

    fn sse(events: &[&str]) -> String {
        events.iter().map(|e| format!("data: {e}\n\n")).collect()
    }

    fn fast_limits() -> Limits {
        Limits {
            connect: Duration::from_secs(2),
            idle: Duration::from_millis(400),
            attempt: Duration::from_secs(5),
            attempts: 2,
            retry_budget: Duration::from_secs(2),
            retry_max: Duration::from_millis(300),
            total: Duration::from_secs(8),
        }
    }

    #[test]
    fn a_stalled_stream_is_retried_then_fails_within_its_limits() {
        // Headers and the first event, then silence (a hung provider): both attempts stall.
        let start = sse(&[r#"{"type":"message_start","message":{"content":[],"usage":{}}}"#]);
        let stall = vec![(0, SSE_HEAD.to_string()), (0, start), (3000, String::new())];
        let base = mock_raw(vec![stall.clone(), stall]);
        let c = Client::with_limits(config(&base, "anthropic"), fast_limits());
        let t = Instant::now();
        let mut retries = 0;
        let err = c.stream(&[json!({ "role": "user", "content": "hi" })], &json!([]), Opts::default(), &AtomicBool::new(false), &mut |e| {
            if let Event::Retry { .. } = e {
                retries += 1;
            }
        });
        assert!(err.unwrap_err().to_string().contains("sent nothing"));
        assert_eq!(retries, 1, "the user hears about the retry");
        assert!(t.elapsed() < Duration::from_secs(3), "took {:?}", t.elapsed());
    }

    /// A Claude stream that keeps reasoning: a thinking delta every 20 ms for 3 s (no quiet moment to notice a stop).
    fn busy_thinking(tool_first: bool) -> Vec<(u64, String)> {
        let mut out = vec![(0, SSE_HEAD.to_string())];
        let mut ev = vec![r#"{"type":"message_start","message":{"content":[],"usage":{"input_tokens":5}}}"#.to_string()];
        if tool_first {
            ev.push(r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"click","input":{}}}"#.into());
            ev.push(r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"id\":4}"}}"#.into());
            ev.push(r#"{"type":"content_block_stop","index":0}"#.into());
        }
        let i = usize::from(tool_first);
        ev.push(format!(r#"{{"type":"content_block_start","index":{i},"content_block":{{"type":"thinking","thinking":"","signature":""}}}}"#));
        out.push((0, sse(&ev.iter().map(String::as_str).collect::<Vec<_>>())));
        for _ in 0..150 {
            out.push((20, sse(&[&format!(r#"{{"type":"content_block_delta","index":{i},"delta":{{"type":"thinking_delta","thinking":"hmm "}}}}"#)])));
        }
        out
    }

    #[test]
    fn a_stop_ends_a_streaming_answer_within_100_ms() {
        let base = mock_raw(vec![busy_thinking(false)]);
        let c = Client::with_limits(config(&base, "anthropic"), fast_limits());
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let stopped = std::sync::Arc::new(std::sync::Mutex::new(None));
        let at = stopped.clone();
        let mut thoughts = 0;
        let err = c.stream(&[json!({ "role": "user", "content": "hi" })], &json!([]), Opts::default(), &cancel, &mut |e| {
            if let Event::Thought(_) = e {
                thoughts += 1;
                if thoughts == 40 {
                    flag.store(true, Ordering::SeqCst);
                    *at.lock().unwrap() = Some(Instant::now());
                }
            }
        });
        let took = stopped.lock().unwrap().expect("stopped mid-stream").elapsed();
        assert_eq!(err.unwrap_err().to_string(), "cancelled");
        println!("stop → model call ended: {took:?}");
        assert!(took < Duration::from_millis(100), "took {took:?}");
    }

    #[test]
    fn a_stop_after_a_tool_call_keeps_what_ran() {
        let base = mock_raw(vec![busy_thinking(true)]);
        let c = Client::with_limits(config(&base, "anthropic"), fast_limits());
        let cancel = AtomicBool::new(false);
        let mut tools = 0;
        let r = c
            .stream(&[json!({ "role": "user", "content": "hi" })], &json!([]), Opts::default(), &cancel, &mut |e| {
                if let Event::Tool(_) = e {
                    tools += 1;
                    cancel.store(true, Ordering::SeqCst);
                }
            })
            .unwrap();
        assert_eq!(tools, 1);
        assert!(r.cut_short);
        assert_eq!(r.tool_calls.len(), 1, "the call that ran stays in the conversation");
        assert_eq!(r.tool_calls[0].arguments["id"], 4);
    }

    #[test]
    fn a_server_that_never_answers_counts_as_stalled() {
        let base = mock_raw(vec![vec![(4000, String::new())], vec![(4000, String::new())]]);
        let c = Client::with_limits(config(&base, "chat"), fast_limits());
        let t = Instant::now();
        assert!(c.chat(&[json!({ "role": "user", "content": "hi" })], &json!([])).is_err());
        assert!(t.elapsed() < Duration::from_secs(3), "took {:?}", t.elapsed());
    }

    #[test]
    fn tool_calls_are_handed_out_before_the_answer_ends() {
        let first = sse(&[
            r#"{"type":"message_start","message":{"content":[],"usage":{"input_tokens":5}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"click","input":{}}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"id\":7}"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
        ]);
        let rest = sse(&[
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t2","name":"done","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"summary\":\"ok\",\"success\":true}"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let base = mock_raw(vec![vec![(0, SSE_HEAD.to_string()), (0, first), (600, rest)]]);
        let c = Client::with_limits(config(&base, "anthropic"), Limits { idle: Duration::from_secs(2), ..fast_limits() });
        let t = Instant::now();
        let mut seen = Vec::new();
        let r = c
            .stream(&[json!({ "role": "user", "content": "go" })], &json!([]), Opts::default(), &AtomicBool::new(false), &mut |e| {
                if let Event::Tool(call) = e {
                    seen.push((call.name.clone(), t.elapsed()));
                }
            })
            .unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].1 < Duration::from_millis(400), "the click came out early: {:?}", seen[0].1);
        assert!(seen[1].1 >= Duration::from_millis(500));
        assert_eq!(r.tool_calls.len(), 2);
        assert!(r.timing.streamed && r.timing.first_tool_ms < 400, "{:?}", r.timing);
        assert_eq!(r.completion_tokens, 9);
    }

    #[test]
    fn a_stream_that_breaks_after_a_tool_call_keeps_what_ran() {
        let first = sse(&[
            r#"{"type":"message_start","message":{"content":[],"usage":{}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"click","input":{}}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"id\":7}"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t2","name":"done","input":{}}}"#,
        ]);
        let base = mock_raw(vec![vec![(0, SSE_HEAD.to_string()), (0, first), (3000, String::new())]]);
        let c = Client::with_limits(config(&base, "anthropic"), fast_limits());
        let r = c.stream(&[json!({ "role": "user", "content": "go" })], &json!([]), Opts::default(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(r.cut_short);
        assert_eq!(r.tool_calls.len(), 1, "the half-written call is left out");
        assert_eq!(r.message["claude_content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn retries_stay_within_the_budget() {
        let busy = "HTTP/1.1 429 X\r\nretry-after: 100\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".to_string();
        let base = mock_raw(vec![vec![(0, busy.clone())], vec![(0, busy)]]);
        let c = Client::with_limits(config(&base, "chat"), fast_limits());
        let t = Instant::now();
        let err = c.chat(&[json!({ "role": "user", "content": "hi" })], &json!([])).unwrap_err().to_string();
        assert!(err.starts_with("model error 429"), "{err}");
        assert!(t.elapsed() < Duration::from_secs(2), "a 100 s retry-after is capped: {:?}", t.elapsed());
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
