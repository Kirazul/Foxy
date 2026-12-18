//! `foxy bench`: measures where Foxy's time goes, on this PC.
//!
//! - Offline (always): the local decision model, instant-command parsing, reading the window in front (UI
//!   Automation), and a screenshot of it. Nothing is clicked or typed.
//! - `--model N`: N short model calls (small talk, low effort) for first-byte and total latency. Uses the API.
//! - `--clocks`: a summary of the latency clocks real tasks wrote (`%LOCALAPPDATA%\Foxy\runs\clocks.jsonl`).

use std::time::Instant;

use anyhow::Result;
use foxy_brain::{Client, Event, Opts, router};
use serde_json::{Value, json};

fn stats(mut ms: Vec<f64>) -> String {
    if ms.is_empty() {
        return "no samples".into();
    }
    ms.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
    format!("p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms (n={})", at(0.5), at(0.95), ms[ms.len() - 1], ms.len())
}

fn time<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t = Instant::now();
    let out = f();
    (out, t.elapsed().as_secs_f64() * 1000.0)
}

const SAMPLES: &[&str] = &[
    "hi", "Hallo foxy.", "salut ça va", "open notepad and type hello", "ouvre la calculatrice et calcule 12 fois 12",
    "was steht auf meinem Bildschirm", "busca vuelos baratos a Roma", "play chess against the computer",
    "مرحبا كيف حالك", "scroll down", "what is 17 times 23", "summarize this page",
];

pub fn run(args: &[String]) -> Result<i32> {
    let model_calls = args.iter().position(|a| a == "--model").map(|i| args.get(i + 1).and_then(|n| n.parse().ok()).unwrap_or(3)).unwrap_or(0);
    if args.iter().any(|a| a == "--clocks") {
        return clocks();
    }
    println!("Foxy bench (offline: nothing is clicked or typed)\n");
    let _ = router::decide("warm up", false);
    let mut decide = Vec::new();
    for _ in 0..50 {
        for s in SAMPLES {
            decide.push(time(|| router::decide(s, false)).1);
        }
    }
    println!("decision model (route + language)  {}", stats(decide));
    let mut parse = Vec::new();
    for _ in 0..50 {
        for s in SAMPLES {
            parse.push(time(|| foxy_brain::instant::parse(s)).1);
        }
    }
    println!("instant command parse              {}", stats(parse));
    for s in ["Hallo foxy.", "hi", "merci beaucoup", "¿qué hay en mi pantalla?", "ouvre le bloc-notes"] {
        let d = router::decide(s, false);
        println!("  {s:28} -> {} ({:.2}), language {}", d.route.name(), d.route_p, d.lang.unwrap_or("fallback"));
    }

    let mut eyes = foxy_eyes::Eyes::new()?;
    let opts = foxy_eyes::SnapshotOptions { max_elements: 120 };
    let front = foxy_eyes::target_window();
    println!("\nwindow in front: {}", front.as_ref().map(|w| format!("{} \"{}\"", w.process, foxy_core::clip(&w.title, 50))).unwrap_or("none".into()));
    let mut read = Vec::new();
    let mut elements = 0;
    for _ in 0..8 {
        let (scene, ms) = time(|| eyes.snapshot(&opts));
        elements = scene.map(|s| s.elements.len()).unwrap_or(0);
        read.push(ms);
    }
    println!("read the window (UI Automation)    {} ({elements} elements)", stats(read));
    let mut shots = Vec::new();
    let mut bytes = 0;
    for _ in 0..8 {
        let (png, ms) = time(|| foxy_eyes::screenshot_png(front.as_ref().map(|w| w.rect), 1280));
        bytes = png.map(|p| p.0.len()).unwrap_or(0);
        shots.push(ms);
    }
    println!("screenshot (capture + PNG, 1280)   {} ({} KB)", stats(shots), bytes / 1024);

    if model_calls > 0 {
        let Some(cfg) = crate::config::model() else { anyhow::bail!("{}", crate::config::NO_KEY) };
        println!("\nmodel: {} ({} calls, small talk, low effort)", cfg.model, model_calls);
        let client = Client::new(cfg);
        let (mut first, mut total) = (Vec::new(), Vec::new());
        let messages = [
            json!({ "role": "system", "content": "You are Foxy. Answer in one short friendly sentence." }),
            json!({ "role": "user", "content": "hi" }),
        ];
        for _ in 0..model_calls {
            let r = client.stream(&messages, &json!([]), Opts { effort: Some("low") }, &Default::default(), &mut |_: Event| {})?;
            first.push(r.timing.first_byte_ms as f64);
            total.push(r.timing.total_ms as f64);
        }
        println!("model first byte                   {}", stats(first));
        println!("model whole answer                 {}", stats(total));
    }
    Ok(0)
}

fn clocks() -> Result<i32> {
    let Some(path) = foxy_brain::clocks_path() else { anyhow::bail!("no LOCALAPPDATA") };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    println!("{} ({} lines)\n", path.display(), lines.len());
    let pick = |kind: &str, key: &str| -> Vec<f64> { lines.iter().filter(|l| l["kind"] == kind).filter_map(|l| l[key].as_f64()).collect() };
    println!("instant commands    {}", stats(pick("instant", "ms")));
    println!("model per step      {}", stats(pick("step", "model_ms")));
    println!("  first byte        {}", stats(pick("step", "first_byte_ms")));
    println!("  first tool call   {}", stats(pick("step", "first_tool_ms").into_iter().filter(|m| *m > 0.0).collect()));
    let actions: Vec<f64> = lines.iter().filter(|l| l["kind"] == "step").flat_map(|l| l["actions"].as_array().cloned().unwrap_or_default()).filter_map(|a| a["ms"].as_f64()).collect();
    println!("each action         {}", stats(actions));
    println!("settle / verify     {}", stats(pick("step", "settle_ms")));
    println!("whole tasks         {}", stats(pick("task", "seconds").into_iter().map(|s| s * 1000.0).collect()));
    let cached: f64 = pick("step", "cached_tokens").iter().sum();
    let input: f64 = pick("step", "input_tokens").iter().sum();
    if input > 0.0 {
        println!("prompt cache        {:.0}% of input tokens read from the cache", 100.0 * cached / input);
    }
    Ok(0)
}
