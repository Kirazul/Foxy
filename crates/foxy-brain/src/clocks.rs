//! Latency clocks: one JSON line per model step and per task, appended to
//! `%LOCALAPPDATA%\Foxy\runs\clocks.jsonl` (or the file `FOXY_CLOCKS` names), so speed is measured on real use,
//! not guessed. Each step line splits the time into model (first byte, first tool call, whole answer), the
//! actions (each tool call) and the settle/verify wait. Errors the GUI can't print go to `errors.log` beside it.
//! `foxy bench` reads and summarizes the clocks.

use std::io::Write;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::agent::Outcome;
use crate::llm::Reply;

/// Where the clocks go (None: nowhere to write).
pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FOXY_CLOCKS").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Foxy").join("runs").join("clocks.jsonl"))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn append(file: PathBuf, line: &str) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Never more than ~5 MB: the oldest half goes.
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > 5_000_000)
        && let Ok(text) = std::fs::read_to_string(&file)
    {
        let _ = std::fs::write(&file, text[text.len() / 2..].split_once('\n').map(|(_, rest)| rest).unwrap_or(""));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{line}");
    }
}

fn write(v: Value) {
    if let Some(p) = path() {
        append(p, &v.to_string());
    }
}

/// One model step: the model's timing and tokens, each action's time, and the settle wait after them.
pub fn step(goal: &str, step: usize, route: &str, reply: &Reply, actions: &[(String, u64)], settle_ms: u64) {
    let t = reply.timing;
    write(json!({
        "kind": "step", "at": now_ms(), "task": foxy_core::clip(goal, 80), "step": step, "route": route,
        "model_ms": t.total_ms, "first_byte_ms": t.first_byte_ms, "first_tool_ms": t.first_tool_ms,
        "attempts": t.attempts, "streamed": t.streamed,
        "input_tokens": reply.prompt_tokens, "cached_tokens": reply.cached_tokens, "cache_write_tokens": reply.cache_write_tokens, "cache_write_1h_tokens": reply.cache_write_1h_tokens,
        "output_tokens": reply.completion_tokens,
        "actions": actions.iter().map(|(name, ms)| json!({ "tool": name, "ms": ms })).collect::<Vec<_>>(),
        "settle_ms": settle_ms,
    }));
}

/// A whole task.
pub fn task(goal: &str, o: &Outcome) {
    write(json!({
        "kind": "task", "at": now_ms(), "task": foxy_core::clip(goal, 80), "success": o.success,
        "seconds": o.seconds, "steps": o.steps, "tokens": o.tokens,
    }));
}

/// An instant command (no model).
pub fn instant(text: &str, ms: f64, ok: bool) {
    write(json!({ "kind": "instant", "at": now_ms(), "task": foxy_core::clip(text, 80), "ms": ms, "success": ok }));
}

/// An error worth keeping (model errors: the GUI build has no console). Printed too with FOXY_DEBUG.
pub fn error(text: &str) {
    if std::env::var_os("FOXY_DEBUG").is_some() {
        eprintln!("foxy: {text}");
    }
    if let Some(p) = path().and_then(|p| Some(p.parent()?.join("errors.log"))) {
        append(p, &format!("{} {}", now_ms(), foxy_core::clip(text, 600)));
    }
}
