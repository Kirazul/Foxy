//! OpenAI's Responses API (`POST /responses`), the native API of OpenAI's reasoning and computer-use models. The
//! loop keeps its conversation in Chat Completions shapes; this module turns it into a Responses request and turns
//! the response back into a [`Reply`].
//!
//! - Stateless (`store: false`): the loop edits its history (old screens become placeholders), so the whole
//!   conversation is sent each step instead of chaining `previous_response_id`.
//! - Assistant turns are replayed exactly as the API sent them, reasoning items (with their `encrypted_content`)
//!   included, so a reasoning model keeps its chain of thought between steps. The raw output is kept in the
//!   assistant message under `RAW_OUTPUT`.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Reply, ToolCall};

/// Where an assistant message keeps the Responses API's original output items.
pub const RAW_OUTPUT: &str = "responses_output";

/// True for the endpoint where Responses is the native API (picked automatically there).
pub fn is_openai(base_url: &str) -> bool {
    base_url.contains("api.openai.com")
}

/// True for models that reason before answering (o-series, gpt-5 and later, codex, computer-use, gpt-oss). Only
/// they accept `reasoning`; older chat models reject it.
pub fn is_reasoning_model(model: &str) -> bool {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    let o_series = m.strip_prefix('o').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    let gpt_major = m.strip_prefix("gpt-").and_then(|r| {
        let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    o_series
        || gpt_major.is_some_and(|v| v >= 5)
        || m.starts_with("gpt-oss")
        || m.contains("codex")
        || m.starts_with("computer-use")
}

/// Reasoning effort: FOXY_REASONING (none|minimal|low|medium|high|xhigh) if set, else "low" for reasoning models
/// (speed first, as on other OpenAI-compatible endpoints), else none at all.
fn effort(model: &str, setting: Option<&str>) -> Option<String> {
    let chosen = setting
        .map(str::trim)
        .filter(|v| matches!(*v, "none" | "minimal" | "low" | "medium" | "high" | "xhigh"))
        .map(String::from);
    chosen.or_else(|| is_reasoning_model(model).then(|| "low".into()))
}

pub fn request(model: &str, messages: &[Value], tools: &Value) -> Value {
    build(model, messages, tools, std::env::var("FOXY_REASONING").ok().as_deref())
}

fn build(model: &str, messages: &[Value], tools: &Value, reasoning: Option<&str>) -> Value {
    let mut instructions = String::new();
    let mut input: Vec<Value> = Vec::new();
    for m in messages {
        match m["role"].as_str().unwrap_or_default() {
            "system" => {
                if !instructions.is_empty() {
                    instructions.push_str("\n\n");
                }
                instructions.push_str(m["content"].as_str().unwrap_or_default());
            }
            "user" => input.push(json!({ "role": "user", "content": user_content(&m["content"]) })),
            "tool" => input.push(json!({
                "type": "function_call_output",
                "call_id": m["tool_call_id"],
                "output": m["content"].as_str().unwrap_or_default(),
            })),
            "assistant" => input.extend(assistant_items(m)),
            _ => {}
        }
    }
    let tools: Vec<Value> = tools
        .as_array()
        .map(|list| {
            list.iter()
                .map(|t| {
                    let f = &t["function"];
                    // Responses makes function tools strict by default, which needs every property required and
                    // no extra properties; Foxy's schemas have optional arguments, so strict mode is off.
                    json!({
                        "type": "function", "name": f["name"], "description": f["description"],
                        "parameters": f["parameters"], "strict": false,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut body = json!({
        "model": model,
        "instructions": instructions,
        "input": input,
        "tools": tools,
        "tool_choice": "auto",
        "parallel_tool_calls": true,
        "store": false,
        // Reasoning tokens count against this budget, so it is roomier than Chat Completions' 4096.
        "max_output_tokens": 16000,
    });
    if let Some(e) = effort(model, reasoning) {
        body["reasoning"] = json!({ "effort": e });
        // Encrypted reasoning comes back by default in stateless mode; asking explicitly keeps older deployments
        // (Azure, gateways) returning it too.
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    body
}

/// Drop the reasoning settings, for a model that rejected them. True if there was something to drop.
pub fn drop_reasoning(body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else { return false };
    let had = obj.remove("reasoning").is_some();
    obj.remove("include");
    had
}

/// A user message's content: plain text stays a string; parts become `input_text` / `input_image`.
fn user_content(content: &Value) -> Value {
    if content.is_string() {
        return content.clone();
    }
    let parts: Vec<Value> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| match p["type"].as_str()? {
            "text" => Some(json!({ "type": "input_text", "text": p["text"] })),
            // "high" keeps screenshots sharp enough to click by image coordinates.
            "image_url" => Some(json!({ "type": "input_image", "image_url": p["image_url"]["url"], "detail": "high" })),
            _ => None,
        })
        .collect();
    json!(parts)
}

/// An assistant turn as input items: the raw output when the API produced it, else rebuilt from Chat shapes.
fn assistant_items(m: &Value) -> Vec<Value> {
    if let Some(raw) = m[RAW_OUTPUT].as_array() {
        return raw.clone();
    }
    let mut items = Vec::new();
    if let Some(text) = m["content"].as_str().filter(|t| !t.trim().is_empty()) {
        items.push(json!({ "role": "assistant", "content": text }));
    }
    for c in m["tool_calls"].as_array().into_iter().flatten() {
        items.push(json!({
            "type": "function_call",
            "call_id": c["id"],
            "name": c["function"]["name"],
            "arguments": c["function"]["arguments"].as_str().unwrap_or("{}"),
        }));
    }
    items
}

pub fn parse(text: &str) -> Result<Reply> {
    let v: Value = serde_json::from_str(text).context("model returned invalid JSON")?;
    if v["status"] == "failed" {
        let why = v["error"]["message"].as_str().unwrap_or("no reason given");
        bail!("the model call failed ({why})");
    }
    let output = v["output"].as_array().cloned().unwrap_or_default();
    let mut texts = Vec::new();
    let mut refusal = None;
    let mut calls = Vec::new();
    let mut tool_calls_json = Vec::new();
    for item in &output {
        match item["type"].as_str().unwrap_or_default() {
            "message" => {
                for c in item["content"].as_array().into_iter().flatten() {
                    match c["type"].as_str().unwrap_or_default() {
                        "output_text" => texts.push(c["text"].as_str().unwrap_or_default().to_string()),
                        "refusal" => refusal = c["refusal"].as_str().map(String::from),
                        _ => {}
                    }
                }
            }
            "function_call" => {
                let id = item["call_id"].as_str().unwrap_or_default().to_string();
                let name = item["name"].as_str().unwrap_or_default().to_string();
                let raw = item["arguments"].as_str().unwrap_or("{}");
                let arguments = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_unparsed": raw }));
                tool_calls_json.push(json!({
                    "id": id, "type": "function", "function": { "name": name, "arguments": raw },
                }));
                calls.push(ToolCall { id, name, arguments });
            }
            _ => {}
        }
    }
    let joined = texts.join("\n").trim().to_string();
    let text = (!joined.is_empty()).then_some(joined);
    if text.is_none() && calls.is_empty() {
        if let Some(why) = refusal {
            bail!("the model declined this request ({why})");
        }
        if v["status"] == "incomplete" {
            let why = v["incomplete_details"]["reason"].as_str().unwrap_or("unknown reason");
            bail!("the model stopped before answering ({why})");
        }
    }
    let mut message = json!({ "role": "assistant", "content": text.clone().unwrap_or_default(), RAW_OUTPUT: output });
    if !tool_calls_json.is_empty() {
        message["tool_calls"] = json!(tool_calls_json);
    }
    let u = &v["usage"];
    Ok(Reply {
        text,
        tool_calls: calls,
        message,
        // input_tokens already includes cached tokens; output_tokens includes reasoning tokens.
        prompt_tokens: u["input_tokens"].as_u64().unwrap_or(0),
        completion_tokens: u["output_tokens"].as_u64().unwrap_or(0),
        cached_tokens: u["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Value {
        json!([{ "type": "function", "function": {
            "name": "click", "description": "Click.", "parameters": { "type": "object" } } }])
    }

    #[test]
    fn builds_a_responses_request() {
        let msgs = vec![
            json!({ "role": "system", "content": "be good" }),
            json!({ "role": "user", "content": "Task: x" }),
            json!({ "role": "user", "content": [
                { "type": "text", "text": "Screenshot" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,cG5n" } } ] }),
            json!({ "role": "assistant", "content": "On it", "tool_calls": [
                { "id": "t1", "type": "function", "function": { "name": "click", "arguments": "{\"id\":4}" } }] }),
            json!({ "role": "tool", "tool_call_id": "t1", "content": "clicked" }),
        ];
        let r = build("gpt-4.1", &msgs, &tools(), None);
        assert_eq!(r["instructions"], "be good");
        assert_eq!(r["store"], false);
        let input = r["input"].as_array().unwrap();
        assert_eq!(input.len(), 5);
        assert_eq!(input[0], json!({ "role": "user", "content": "Task: x" }));
        assert_eq!(input[1]["content"][0], json!({ "type": "input_text", "text": "Screenshot" }));
        assert_eq!(input[1]["content"][1]["type"], "input_image");
        assert_eq!(input[1]["content"][1]["image_url"], "data:image/png;base64,cG5n");
        assert_eq!(input[2], json!({ "role": "assistant", "content": "On it" }));
        assert_eq!(input[3]["type"], "function_call");
        assert_eq!(input[3]["call_id"], "t1");
        assert_eq!(input[3]["arguments"], "{\"id\":4}");
        assert_eq!(input[4], json!({ "type": "function_call_output", "call_id": "t1", "output": "clicked" }));
        let t = &r["tools"][0];
        assert_eq!((t["type"].as_str(), t["name"].as_str(), t["strict"].as_bool()), (Some("function"), Some("click"), Some(false)));
        assert_eq!(t["parameters"]["type"], "object");
        assert!(r.get("reasoning").is_none(), "gpt-4.1 does not reason");
        assert!(r.get("include").is_none());
    }

    #[test]
    fn reasoning_effort_follows_the_model_and_setting() {
        let r = build("gpt-5-mini", &[], &tools(), None);
        assert_eq!(r["reasoning"]["effort"], "low");
        assert_eq!(r["include"][0], "reasoning.encrypted_content");
        assert_eq!(build("o4-mini", &[], &tools(), Some("high"))["reasoning"]["effort"], "high");
        assert_eq!(build("gpt-5.6", &[], &tools(), Some("bogus"))["reasoning"]["effort"], "low");
        assert_eq!(build("gpt-4o", &[], &tools(), Some("medium"))["reasoning"]["effort"], "medium", "explicit wins");
        let mut b = build("gpt-5", &[], &tools(), None);
        assert!(drop_reasoning(&mut b));
        assert!(b.get("reasoning").is_none() && b.get("include").is_none());
        assert!(!drop_reasoning(&mut b));
    }

    #[test]
    fn knows_reasoning_models() {
        for m in ["o3", "o4-mini", "gpt-5", "gpt-5.6-mini", "gpt-6", "openai/gpt-oss-120b", "gpt-5-codex", "computer-use-preview"] {
            assert!(is_reasoning_model(m), "{m}");
        }
        for m in ["gpt-4o", "gpt-4.1-mini", "omni-moderation-latest", "llama-3.3-70b"] {
            assert!(!is_reasoning_model(m), "{m}");
        }
    }

    const REPLY: &str = r#"{"id":"resp_1","object":"response","status":"completed","output":[
        {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAA"},
        {"type":"message","id":"msg_1","status":"completed","role":"assistant","phase":"commentary",
         "content":[{"type":"output_text","text":"Opening it","annotations":[]}]},
        {"type":"function_call","id":"fc_1","call_id":"call_9","name":"click","arguments":"{\"id\":2}","status":"completed"}],
        "usage":{"input_tokens":120,"input_tokens_details":{"cached_tokens":100},"output_tokens":30,
        "output_tokens_details":{"reasoning_tokens":20},"total_tokens":150}}"#;

    #[test]
    fn parses_text_calls_and_usage() {
        let r = parse(REPLY).unwrap();
        assert_eq!(r.text.as_deref(), Some("Opening it"));
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].id, "call_9", "the call id, not the item id, pairs with the output");
        assert_eq!(r.tool_calls[0].arguments["id"], 2);
        assert_eq!(r.message["tool_calls"][0]["function"]["arguments"], "{\"id\":2}");
        assert_eq!((r.prompt_tokens, r.completion_tokens), (120, 30));
    }

    #[test]
    fn replays_raw_output_with_reasoning() {
        let r = parse(REPLY).unwrap();
        let msgs = vec![r.message, json!({ "role": "tool", "tool_call_id": "call_9", "content": "ok" })];
        let req = build("gpt-5", &msgs, &tools(), None);
        let input = req["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["type"], "reasoning");
        assert_eq!(input[0]["encrypted_content"], "gAAA", "reasoning goes back unchanged");
        assert_eq!(input[1]["phase"], "commentary");
        assert_eq!(input[2]["call_id"], "call_9");
        assert_eq!(input[3]["call_id"], "call_9");
    }

    #[test]
    fn bad_arguments_are_kept_not_dropped() {
        let body = r#"{"status":"completed","output":[
            {"type":"function_call","call_id":"c1","name":"type_text","arguments":"not json"}]}"#;
        let r = parse(body).unwrap();
        assert_eq!(r.tool_calls[0].arguments["_unparsed"], "not json");
        assert!(r.text.is_none());
    }

    #[test]
    fn failures_refusals_and_truncation_are_errors() {
        let failed = r#"{"status":"failed","error":{"code":"server_error","message":"boom"},"output":[]}"#;
        assert!(parse(failed).unwrap_err().to_string().contains("boom"));
        let refused = r#"{"status":"completed","output":[{"type":"message","role":"assistant",
            "content":[{"type":"refusal","refusal":"no"}]}]}"#;
        assert!(parse(refused).unwrap_err().to_string().contains("declined"));
        let cut = r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},
            "output":[{"type":"reasoning","id":"rs_1","summary":[]}]}"#;
        assert!(parse(cut).unwrap_err().to_string().contains("max_output_tokens"));
        // A cut-off reply that still has a usable call is kept.
        let partial = r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},
            "output":[{"type":"function_call","call_id":"c1","name":"wait","arguments":"{}"}]}"#;
        assert_eq!(parse(partial).unwrap().tool_calls.len(), 1);
    }
}
