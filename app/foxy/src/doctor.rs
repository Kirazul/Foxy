//! `foxy doctor`: checks everything Foxy needs on this PC and prints a plain report.

use std::time::{Duration, Instant};

use anyhow::Result;

use crate::models;

fn line(ok: bool, what: &str, detail: &str) -> bool {
    println!("  [{}] {what}{}", if ok { "ok" } else { "!!" }, if detail.is_empty() { String::new() } else { format!(": {detail}") });
    ok
}

/// Offline speech-to-text: where the engine is, and that it loads and transcribes.
fn local_voice() -> bool {
    use foxy_voice::local;
    const WHAT: &str = "voice (offline speech-to-text)";
    let Some(dir) = local::installed() else {
        let mb = local::download_size() / 1_000_000;
        return line(true, WHAT, &format!("not downloaded yet; Foxy fetches it once ({mb} MB) the first time you talk"));
    };
    let loaded = match local::load() {
        Ok(t) => t,
        Err(e) => return line(false, WHAT, &format!("{e:#} (in {})", dir.display())),
    };
    let t = Instant::now();
    match local::transcribe_samples(&[0i16; foxy_voice::SAMPLE_RATE as usize], foxy_voice::SAMPLE_RATE) {
        Ok(_) => line(
            true,
            WHAT,
            &format!("{}: loads in {} ms, 1 s of audio in {} ms ({})", local::MODEL_NAME, loaded.as_millis(), t.elapsed().as_millis(), dir.display()),
        ),
        Err(e) => line(false, WHAT, &format!("{e:#}")),
    }
}

/// The wake word: on or off, and whether its model loads (it needs the speech engine's runtime).
fn wake_word() -> bool {
    use foxy_voice::wake;
    const WHAT: &str = "wake word (\"Foxy\")";
    if !crate::config::wake_word() {
        return line(true, WHAT, "off (Settings › Voice)");
    }
    if foxy_voice::local::installed().is_none() {
        return line(true, WHAT, "on; starts once the voice engine is downloaded");
    }
    if wake::model_folder().is_none() {
        let mb = wake::download_size() / 1_000_000;
        return line(true, WHAT, &format!("on; Foxy fetches its model once ({mb} MB) when he starts"));
    }
    let t = Instant::now();
    match wake::Detector::new() {
        Ok(_) => line(true, WHAT, &format!("on; model loads in {} ms", t.elapsed().as_millis())),
        Err(e) => line(false, WHAT, &format!("{e:#}")),
    }
}

pub fn run() -> Result<i32> {
    println!("Foxy doctor ({})\n", env!("CARGO_PKG_VERSION"));
    let mut all = true;

    // Model key and endpoint.
    match crate::config::model() {
        None => all &= line(false, "model key", "not set (open Settings from the tray icon, or setx FOXY_API_KEY \"your-key\")"),
        Some(cfg) => {
            let kind = match models::kind(&cfg.base_url) {
                models::Kind::Claude => "Claude API",
                models::Kind::OpenAi => "OpenAI-compatible",
            };
            line(true, "model key", &format!("found, model {} at {} ({kind})", cfg.model, cfg.base_url));
            match models::list(&cfg.base_url, &cfg.api_key) {
                Ok((ids, ms)) => {
                    let listed = ids.contains(&cfg.model);
                    let detail = format!("reachable in {ms} ms, {} models{}", ids.len(), if listed { ", yours is listed" } else { "" });
                    all &= line(true, "model endpoint", &detail);
                }
                Err(e) => all &= line(false, "model endpoint", &e),
            }
        }
    }

    all &= local_voice(); // offline: needs no key
    all &= wake_word();

    // Screen reading.
    match foxy_eyes::Eyes::new() {
        Err(e) => all &= line(false, "UI Automation", &e.to_string()),
        Ok(mut eyes) => {
            let opts = foxy_eyes::SnapshotOptions::default();
            let _ = eyes.snapshot(&opts);
            let t = Instant::now();
            match eyes.snapshot(&opts) {
                Ok(s) => all &= line(true, "UI Automation", &format!("\"{}\": {} elements in {} ms", foxy_core::clip(&s.window_title, 40), s.elements.len(), t.elapsed().as_millis())),
                Err(e) => all &= line(false, "UI Automation", &e.to_string()),
            }
        }
    }
    let t = Instant::now();
    match foxy_eyes::screenshot_png(None, 1568) {
        Ok((png, r)) => all &= line(true, "screenshot", &format!("{}x{} → {} KB in {} ms", r.w, r.h, png.len() / 1024, t.elapsed().as_millis())),
        Err(e) => all &= line(false, "screenshot", &e.to_string()),
    }
    let t = Instant::now();
    match foxy_eyes::ocr(None) {
        Ok(lines) => all &= line(true, "OCR (Windows.Media.Ocr)", &format!("{} lines in {} ms", lines.len(), t.elapsed().as_millis())),
        Err(e) => all &= line(false, "OCR (Windows.Media.Ocr)", &e.to_string()),
    }

    // Microphone.
    match foxy_voice::Recorder::start() {
        Ok(rec) => {
            std::thread::sleep(Duration::from_millis(300));
            let level = rec.level();
            let _ = rec.stop();
            line(true, "microphone", &format!("recording works (level {level:.2})"));
        }
        Err(e) => {
            line(false, "microphone", &format!("{e} (voice won't work; typing still does)"));
        }
    }

    println!("\n{}", if all { "All good." } else { "Some checks failed (see !! above)." });
    Ok(if all { 0 } else { 1 })
}
