//! A small model client. Speaks OpenAI-compatible Chat Completions (Groq, OpenRouter, DeepSeek, LM Studio,
//! llama.cpp…) and, when the endpoint is Anthropic's, Claude's native Messages API. The agent loop always works in
//! Chat Completions shapes; [`anthropic`] translates on the way out and back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use foxy_core::ModelConfig;
use serde_json::{Value, json};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

mod anthropic;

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

pub struct Client {
    agent: ureq::Agent,
    cfg: ModelConfig,
}

impl Client {
    pub fn new(cfg: ModelConfig) -> Client {
        let agent = ureq::Agent::config_builder()
            .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .user_agent(foxy_core::USER_AGENT)
            .build()
            .new_agent();
        Client { agent, cfg }
    }

    pub fn config(&self) -> &ModelConfig {
        &self.cfg
    }

    /// One Chat Completions call. Retries rate limits and server errors a few times.
    pub fn chat(&self, messages: &[Value], tools: &Value) -> Result<Reply> {
        self.chat_cancellable(messages, tools, &AtomicBool::new(false), &|_| {})
    }

    /// Like [`Client::chat`], but gives up between attempts (and during back-off) once `cancel` is set.
    /// `notify` hears about waits (rate limits), so the user never mistakes a pause for a hang.
    pub fn chat_cancellable(
        &self,
        messages: &[Value],
        tools: &Value,
        cancel: &AtomicBool,
        notify: &dyn Fn(&str),
    ) -> Result<Reply> {
        let claude = anthropic::is_anthropic(&self.cfg.base_url);
        let (url, body) = if claude {
            (format!("{}/messages", self.cfg.base_url), anthropic::request(&self.cfg.model, messages, tools))
        } else {
            (format!("{}/chat/completions", self.cfg.base_url), self.openai_body(messages, tools))
        };
        let mut wait = Duration::from_millis(1500);
        for attempt in 0..5 {
            if cancel.load(Ordering::SeqCst) {
                bail!("cancelled");
            }
            let req = self.agent.post(&url);
            let req = if claude {
                req.header("x-api-key", &self.cfg.api_key)
                    .header("anthropic-version", anthropic::VERSION)
                    .header("anthropic-beta", anthropic::BETAS)
            } else {
                req.header("Authorization", &format!("Bearer {}", self.cfg.api_key))
            };
            let mut res = req.send_json(&body).context("could not reach the model endpoint")?;
            let status = res.status().as_u16();
            let text = res.body_mut().read_to_string().unwrap_or_default();
            if status == 200 {
                return if claude { anthropic::parse(&text) } else { parse_reply(&text) };
            }
            // 529 is Anthropic's "overloaded".
            let retryable = status == 429 || status >= 500;
            if !retryable || attempt == 4 {
                bail!("model error {status}: {}", foxy_core::clip(&redact(&text, &self.cfg.api_key), 300));
            }
            let retry_after = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<f64>().ok())
                .map(|s| Duration::from_secs_f64(s.min(30.0)));
            let pause = retry_after.unwrap_or(wait);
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

    fn openai_body(&self, messages: &[Value], tools: &Value) -> Value {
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
    fn bad_arguments_are_kept_not_dropped() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"c1","type":"function","function":{"name":"type_text","arguments":"not json"}}]}}]}"#;
        let r = parse_reply(body).unwrap();
        assert_eq!(r.tool_calls[0].arguments["_unparsed"], "not json");
        assert!(r.text.is_none());
    }
}
