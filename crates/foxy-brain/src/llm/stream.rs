//! Streamed answers (server-sent events), put back together while they arrive.
//!
//! Each tool call is handed out the moment its last byte arrives, so Foxy can act on it while the model is still
//! writing the next one. When the stream ends, the accumulated answer is turned into the same JSON the
//! non-streamed API returns and parsed by the usual code, so a streamed and a non-streamed answer are identical.

use serde_json::{Value, json};

use super::ToolCall;

/// What one server-sent event produced.
#[derive(Debug, PartialEq)]
pub enum Piece {
    /// More of the visible answer text.
    Text(String),
    /// More of the model's summarized reasoning (Claude's thinking, display "summarized").
    Thought(String),
    /// A complete tool call.
    Tool(ToolCall),
    /// The provider reported an error inside the stream (e.g. "overloaded").
    Error(String),
}

/// The JSON payload of an SSE `data:` line, or None for other lines (event names, comments, blank lines).
pub fn data(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("data:")?;
    Some(rest.strip_prefix(' ').unwrap_or(rest).trim_end_matches('\r'))
}

/// Parses tool input JSON the way the non-streamed path does: bad JSON is kept, never dropped.
fn arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_unparsed": raw }))
}

/// Claude's Messages stream: `message_start`, `content_block_start/delta/stop`, `message_delta`, `message_stop`.
#[derive(Default)]
pub struct Claude {
    message: Value,
    blocks: Vec<Value>,
    /// Tool input JSON as it arrives, per block index.
    partial: Vec<String>,
    /// Blocks whose content_block_stop arrived.
    stopped: Vec<bool>,
    pub done: bool,
}

impl Claude {
    pub fn feed(&mut self, data: &str) -> Vec<Piece> {
        let Ok(ev) = serde_json::from_str::<Value>(data) else { return Vec::new() };
        let index = ev["index"].as_u64().unwrap_or(0) as usize;
        match ev["type"].as_str().unwrap_or_default() {
            "message_start" => self.message = ev["message"].clone(),
            "content_block_start" => {
                while self.blocks.len() <= index {
                    self.blocks.push(Value::Null);
                    self.partial.push(String::new());
                    self.stopped.push(false);
                }
                self.blocks[index] = ev["content_block"].clone();
            }
            "content_block_delta" => {
                let Some(block) = self.blocks.get_mut(index) else { return Vec::new() };
                let d = &ev["delta"];
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or_default();
                        let joined = format!("{}{t}", block["text"].as_str().unwrap_or_default());
                        block["text"] = json!(joined);
                        return vec![Piece::Text(t.to_string())];
                    }
                    "thinking_delta" => {
                        let t = d["thinking"].as_str().unwrap_or_default();
                        let joined = format!("{}{t}", block["thinking"].as_str().unwrap_or_default());
                        block["thinking"] = json!(joined);
                        if !t.is_empty() {
                            return vec![Piece::Thought(t.to_string())];
                        }
                    }
                    "signature_delta" => block["signature"] = d["signature"].clone(),
                    "input_json_delta" => self.partial[index].push_str(d["partial_json"].as_str().unwrap_or_default()),
                    "citations_delta" => {}
                    _ => {}
                }
            }
            "content_block_stop" => {
                let Some(block) = self.blocks.get_mut(index) else { return Vec::new() };
                self.stopped[index] = true;
                if block["type"] == "tool_use" {
                    let input = arguments(&self.partial[index]);
                    block["input"] = input.clone();
                    let call = ToolCall {
                        id: block["id"].as_str().unwrap_or_default().to_string(),
                        name: block["name"].as_str().unwrap_or_default().to_string(),
                        arguments: input,
                    };
                    return vec![Piece::Tool(call)];
                }
            }
            "message_delta" => {
                for (k, v) in ev["delta"].as_object().into_iter().flatten() {
                    self.message[k] = v.clone();
                }
                for (k, v) in ev["usage"].as_object().into_iter().flatten() {
                    self.message["usage"][k] = v.clone();
                }
            }
            "message_stop" => self.done = true,
            "error" => {
                let why = ev["error"]["message"].as_str().or(ev["error"]["type"].as_str()).unwrap_or("stream error");
                return vec![Piece::Error(why.to_string())];
            }
            _ => {}
        }
        Vec::new()
    }

    /// The answer as the non-streamed API would have returned it (also for a stream cut short: the blocks that
    /// finished, nothing half-written).
    pub fn message(&self) -> Value {
        let mut m = self.message.clone();
        if !m.is_object() {
            m = json!({});
        }
        let finished: Vec<Value> = self
            .blocks
            .iter()
            .zip(&self.stopped)
            .filter(|(b, stopped)| **stopped && !b.is_null())
            .map(|(b, _)| b.clone())
            .collect();
        m["content"] = json!(finished);
        m
    }
}

/// An OpenAI-compatible Chat Completions stream: `choices[0].delta` with content and tool call fragments.
#[derive(Default)]
pub struct Chat {
    content: String,
    /// (id, name, arguments) per tool call index.
    calls: Vec<(String, String, String)>,
    /// Calls already handed out.
    sent: usize,
    usage: Value,
    pub done: bool,
}

impl Chat {
    pub fn feed(&mut self, data: &str) -> Vec<Piece> {
        if data.trim() == "[DONE]" {
            self.done = true;
            return self.flush(usize::MAX);
        }
        let Ok(ev) = serde_json::from_str::<Value>(data) else { return Vec::new() };
        if let Some(e) = ev.get("error").filter(|e| !e.is_null()) {
            return vec![Piece::Error(e["message"].as_str().unwrap_or("stream error").to_string())];
        }
        if ev["usage"].is_object() {
            self.usage = ev["usage"].clone();
        }
        let mut out = Vec::new();
        let choice = &ev["choices"][0];
        let delta = &choice["delta"];
        if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
            self.content.push_str(t);
            out.push(Piece::Text(t.to_string()));
        }
        for c in delta["tool_calls"].as_array().into_iter().flatten() {
            let i = c["index"].as_u64().unwrap_or(self.calls.len().saturating_sub(1) as u64) as usize;
            // A new index means every earlier call is complete.
            out.extend(self.flush(i));
            while self.calls.len() <= i {
                self.calls.push(Default::default());
            }
            let slot = &mut self.calls[i];
            if let Some(id) = c["id"].as_str().filter(|s| !s.is_empty()) {
                slot.0 = id.to_string();
            }
            if let Some(n) = c["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                slot.1.push_str(n);
            }
            slot.2.push_str(c["function"]["arguments"].as_str().unwrap_or_default());
        }
        if choice["finish_reason"].is_string() {
            out.extend(self.flush(usize::MAX));
        }
        out
    }

    /// Hands out the calls before index `upto` that weren't yet.
    fn flush(&mut self, upto: usize) -> Vec<Piece> {
        let end = upto.min(self.calls.len());
        let mut out = Vec::new();
        while self.sent < end {
            let (id, name, args) = &self.calls[self.sent];
            out.push(Piece::Tool(ToolCall { id: id.clone(), name: name.clone(), arguments: arguments(args) }));
            self.sent += 1;
        }
        out
    }

    /// The answer as a non-streamed Chat Completions response (only the calls already handed out).
    pub fn message(&self) -> Value {
        let calls: Vec<Value> = self.calls[..self.sent]
            .iter()
            .map(|(id, name, args)| json!({ "id": id, "type": "function", "function": { "name": name, "arguments": args } }))
            .collect();
        let mut msg = json!({ "role": "assistant", "content": self.content });
        if !calls.is_empty() {
            msg["tool_calls"] = json!(calls);
        }
        json!({ "choices": [{ "message": msg }], "usage": self.usage })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_tool_calls_come_out_as_soon_as_they_end() {
        let mut s = Claude::default();
        let lines = [
            r#"{"type":"message_start","message":{"id":"m1","role":"assistant","content":[],"usage":{"input_tokens":10,"cache_read_input_tokens":90}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Typing "}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"now."}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"click","input":{}}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"id\":"}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"4}"}}"#,
        ];
        let mut pieces = Vec::new();
        for l in lines {
            pieces.extend(s.feed(l));
        }
        assert_eq!(pieces, vec![Piece::Text("Typing ".into()), Piece::Text("now.".into())]);
        let out = s.feed(r#"{"type":"content_block_stop","index":2}"#);
        assert_eq!(out, vec![Piece::Tool(ToolCall { id: "t1".into(), name: "click".into(), arguments: json!({ "id": 4 }) })]);
        // A second call still being written is not in a message cut short here.
        s.feed(r#"{"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"t2","name":"done","input":{}}}"#);
        assert_eq!(s.message()["content"].as_array().unwrap().len(), 3, "only finished blocks");
        s.feed(r#"{"type":"content_block_stop","index":3}"#);
        s.feed(r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}"#);
        s.feed(r#"{"type":"message_stop"}"#);
        assert!(s.done);
        let r = crate::llm::anthropic::parse(&s.message().to_string()).unwrap();
        assert_eq!(r.text.as_deref(), Some("Typing now."));
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(r.tool_calls[1].arguments, json!({}));
        assert_eq!(r.prompt_tokens, 100);
        assert_eq!(r.completion_tokens, 42);
        assert_eq!(r.message["claude_content"][0]["signature"], "sig", "thinking replays unchanged");
        assert_eq!(s.feed(r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#), vec![Piece::Error("Overloaded".into())]);
    }

    #[test]
    fn chat_calls_complete_when_the_next_one_starts() {
        let mut s = Chat::default();
        let a = s.feed(r#"{"choices":[{"delta":{"content":"On it"}}]}"#);
        assert_eq!(a, vec![Piece::Text("On it".into())]);
        assert!(s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"click","arguments":"{\"id\""}}]}}]}"#).is_empty());
        assert!(s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":3}"}}]}}]}"#).is_empty());
        let b = s.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","function":{"name":"done","arguments":""}}]}}]}"#);
        assert_eq!(b, vec![Piece::Tool(ToolCall { id: "c1".into(), name: "click".into(), arguments: json!({ "id": 3 }) })]);
        let c = s.feed(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#);
        assert!(matches!(&c[..], [Piece::Tool(t)] if t.name == "done"));
        assert!(s.feed("[DONE]").is_empty());
        let r = crate::llm::parse_reply(&s.message().to_string()).unwrap();
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(r.text.as_deref(), Some("On it"));
    }

    #[test]
    fn sse_data_lines() {
        assert_eq!(data("data: {\"a\":1}"), Some("{\"a\":1}"));
        assert_eq!(data("data:[DONE]\r"), Some("[DONE]"));
        assert_eq!(data("event: ping"), None);
        assert_eq!(data(""), None);
    }
}
