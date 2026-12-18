//! Claude's native Messages API. The loop keeps its conversation in Chat Completions shapes; this module turns it
//! into a Messages request and turns the response back into a [`Reply`].
//!
//! - Assistant turns are replayed exactly as Claude sent them (thinking blocks included): the raw content is kept
//!   in the assistant message under `CLAUDE_CONTENT`.
//! - The loop replaces old screens with a placeholder, which edits history. Thinking blocks bound to the old
//!   history are then dropped by the API (`drop_block`) instead of failing the request.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Reply, ToolCall};

pub const VERSION: &str = "2026-10-21";
pub const BETAS: &str = "thinking-binding-controls-2026-08-01";
/// Where an assistant message keeps Claude's original content blocks.
const CLAUDE_CONTENT: &str = "claude_content";

pub fn is_anthropic(base_url: &str) -> bool {
    base_url.contains("api.anthropic.com")
}

/// Thinking effort: the call's own (a greeting needs little), else FOXY_REASONING=low|medium|high|xhigh|max, else
/// "medium" (Claude Haiku 5.5's own default).
fn effort(own: Option<&str>) -> String {
    let valid = |v: &str| matches!(v, "low" | "medium" | "high" | "xhigh" | "max");
    if let Some(e) = own.filter(|e| valid(e)) {
        return e.into();
    }
    std::env::var("FOXY_REASONING").ok().filter(|v| valid(v)).unwrap_or_else(|| "medium".into())
}

#[cfg(test)]
pub fn request(model: &str, messages: &[Value], tools: &Value) -> Value {
    request_with(model, messages, tools, None)
}

/// The Messages request. Caching: an explicit breakpoint on the system prompt (tools and system, the big stable
/// part, always get a read point, whatever happens to the history later) kept for an hour, since tasks often come
/// more than 5 minutes apart (a write costs 2x instead of 1.25x, every later task in the hour reads at 0.1x), plus
/// automatic caching of the growing conversation (the top-level `cache_control`, 5 minutes: steps are seconds apart
/// and the agent loop only appends, so each step reads the whole earlier conversation from the cache).
pub fn request_with(model: &str, messages: &[Value], tools: &Value, own_effort: Option<&str>) -> Value {
    let mut system = String::new();
    let mut out: Vec<Value> = Vec::new();
    let mut push = |role: &str, blocks: Vec<Value>| {
        // Consecutive turns of one role become one turn (tool results first, as the API expects).
        if let Some(last) = out.last_mut()
            && last["role"] == role
            && let Some(arr) = last["content"].as_array_mut()
        {
            arr.extend(blocks);
            return;
        }
        out.push(json!({ "role": role, "content": blocks }));
    };
    for m in messages {
        match m["role"].as_str().unwrap_or_default() {
            "system" => system.push_str(m["content"].as_str().unwrap_or_default()),
            "user" => push("user", user_blocks(&m["content"])),
            "tool" => push(
                "user",
                vec![json!({
                    "type": "tool_result",
                    "tool_use_id": m["tool_call_id"],
                    "content": m["content"].as_str().unwrap_or_default(),
                })],
            ),
            "assistant" => push("assistant", assistant_blocks(m)),
            _ => {}
        }
    }
    let tools: Vec<Value> = tools
        .as_array()
        .map(|list| {
            list.iter()
                .map(|t| {
                    let f = &t["function"];
                    json!({ "name": f["name"], "description": f["description"], "input_schema": f["parameters"] })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "model": model,
        "max_tokens": 16000,
        "system": [{ "type": "text", "text": system, "cache_control": { "type": "ephemeral", "ttl": "1h" } }],
        "messages": out,
        "tools": tools,
        "tool_choice": { "type": "auto" },
        // "summarized": short readable notes of the model's reasoning stream in while it thinks, so the user sees
        // what it is working on instead of a silent wait (billing is the same as the default "omitted").
        "thinking": { "type": "adaptive", "display": "summarized", "block_binding": { "prefix_mismatch_behavior": "drop_block" } },
        "output_config": { "effort": effort(own_effort) },
        // Caches the conversation so far between steps (the 1-hour entry above comes first, as the API requires).
        "cache_control": { "type": "ephemeral" },
    })
}

/// A one-word answer as fast as the model gives one: thinking off (allowed at low effort), no tools, a few tokens.
pub fn quick(model: &str, messages: &[Value]) -> Value {
    let system: String = messages.iter().filter(|m| m["role"] == "system").filter_map(|m| m["content"].as_str()).collect();
    let out: Vec<Value> = messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| json!({ "role": "user", "content": user_blocks(&m["content"]) }))
        .collect();
    json!({
        "model": model,
        "max_tokens": 16,
        "system": system,
        "messages": out,
        "thinking": { "type": "disabled" },
        "output_config": { "effort": "low" },
    })
}

fn user_blocks(content: &Value) -> Vec<Value> {
    if let Some(text) = content.as_str() {
        return vec![json!({ "type": "text", "text": text })];
    }
    let Some(parts) = content.as_array() else { return Vec::new() };
    parts
        .iter()
        .filter_map(|p| match p["type"].as_str()? {
            "text" => Some(json!({ "type": "text", "text": p["text"] })),
            "image_url" => {
                let url = p["image_url"]["url"].as_str()?;
                let (meta, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
                Some(json!({ "type": "image", "source": { "type": "base64", "media_type": meta, "data": data } }))
            }
            _ => None,
        })
        .collect()
}

fn assistant_blocks(m: &Value) -> Vec<Value> {
    if let Some(raw) = m[CLAUDE_CONTENT].as_array() {
        return raw.clone();
    }
    let mut blocks = Vec::new();
    if let Some(text) = m["content"].as_str().filter(|t| !t.trim().is_empty()) {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for c in m["tool_calls"].as_array().into_iter().flatten() {
        let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
        let input: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
        blocks.push(json!({ "type": "tool_use", "id": c["id"], "name": c["function"]["name"], "input": input }));
    }
    blocks
}

pub fn parse(text: &str) -> Result<Reply> {
    let v: Value = serde_json::from_str(text).context("model returned invalid JSON")?;
    if v["stop_reason"] == "refusal" {
        let why = v["stop_details"]["explanation"].as_str().unwrap_or("no reason given");
        bail!("the model declined this request ({why})");
    }
    let content = v["content"].as_array().cloned().unwrap_or_default();
    let mut texts = Vec::new();
    let mut calls = Vec::new();
    let mut tool_calls_json = Vec::new();
    for b in &content {
        match b["type"].as_str().unwrap_or_default() {
            "text" => texts.push(b["text"].as_str().unwrap_or_default().to_string()),
            "tool_use" => {
                let id = b["id"].as_str().unwrap_or_default().to_string();
                let name = b["name"].as_str().unwrap_or_default().to_string();
                tool_calls_json.push(json!({
                    "id": id, "type": "function",
                    "function": { "name": name, "arguments": b["input"].to_string() },
                }));
                calls.push(ToolCall { id, name, arguments: b["input"].clone() });
            }
            _ => {}
        }
    }
    let joined = texts.join("\n").trim().to_string();
    let text = (!joined.is_empty()).then_some(joined);
    let mut message = json!({ "role": "assistant", "content": text.clone().unwrap_or_default(), CLAUDE_CONTENT: content });
    if !tool_calls_json.is_empty() {
        message["tool_calls"] = json!(tool_calls_json);
    }
    let u = &v["usage"];
    let cached = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
    let input = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
        .iter()
        .map(|k| u[*k].as_u64().unwrap_or(0))
        .sum();
    Ok(Reply {
        text,
        tool_calls: calls,
        message,
        prompt_tokens: input,
        completion_tokens: u["output_tokens"].as_u64().unwrap_or(0),
        cached_tokens: cached,
        cache_write_tokens: u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
        cache_write_1h_tokens: u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_messages_request() {
        let tools = json!([{ "type": "function", "function": {
            "name": "click", "description": "Click.", "parameters": { "type": "object" } } }]);
        let msgs = vec![
            json!({ "role": "system", "content": "be good" }),
            json!({ "role": "user", "content": "Task: x" }),
            json!({ "role": "user", "content": "Screen now: a" }),
            json!({ "role": "assistant", "content": "", "tool_calls": [
                { "id": "t1", "type": "function", "function": { "name": "click", "arguments": "{\"id\":4}" } }] }),
            json!({ "role": "tool", "tool_call_id": "t1", "content": "clicked" }),
            json!({ "role": "user", "content": "Screen now: b" }),
        ];
        let r = request("claude-haiku-5-5", &msgs, &tools);
        assert_eq!(r["system"][0]["text"], "be good");
        assert_eq!(r["system"][0]["cache_control"]["type"], "ephemeral", "tools + system always cached");
        assert_eq!(r["system"][0]["cache_control"]["ttl"], "1h", "and kept between tasks");
        assert_eq!(r["cache_control"]["type"], "ephemeral", "the growing conversation is cached too");
        assert!(r["cache_control"].get("ttl").is_none(), "for 5 minutes: shorter entries come after longer ones");
        let m = r["messages"].as_array().unwrap();
        assert_eq!(m.len(), 3, "user turns merge, alternation holds");
        assert_eq!(m[0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(m[1]["content"][0]["type"], "tool_use");
        assert_eq!(m[1]["content"][0]["input"]["id"], 4);
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
        assert_eq!(m[2]["content"][1]["text"], "Screen now: b");
        assert_eq!(r["tools"][0]["input_schema"]["type"], "object");
        assert!(r.get("temperature").is_none());
    }

    #[test]
    fn parses_and_replays_raw_content() {
        let body = r#"{"content":[{"type":"thinking","thinking":"","signature":"sig"},
            {"type":"text","text":"On it"},{"type":"tool_use","id":"t9","name":"click","input":{"id":2}}],
            "stop_reason":"tool_use","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":5}}"#;
        let r = parse(body).unwrap();
        assert_eq!(r.text.as_deref(), Some("On it"));
        assert_eq!(r.tool_calls[0].arguments["id"], 2);
        assert_eq!(r.prompt_tokens, 100);
        let back = assistant_blocks(&r.message);
        assert_eq!(back[0]["type"], "thinking", "thinking blocks go back unchanged");
        assert_eq!(back[0]["signature"], "sig");
    }

    #[test]
    fn refusals_are_errors() {
        let body = r#"{"content":[],"stop_reason":"refusal","stop_details":{"type":"refusal","explanation":"x"}}"#;
        assert!(parse(body).is_err());
    }
}
