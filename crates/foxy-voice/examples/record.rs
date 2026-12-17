//! Record from the default microphone and transcribe:
//! `cargo run -p foxy-voice --example record -- [seconds]` (default 3). Transcribes only if an API key is set.

use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let secs: f32 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let rec = foxy_voice::Recorder::start()?;
    println!("recording {secs} s...");
    let start = Instant::now();
    let mut peak = 0f32;
    while start.elapsed() < Duration::from_secs_f32(secs) {
        std::thread::sleep(Duration::from_millis(250));
        let l = rec.level();
        peak = peak.max(l);
        println!("level {l:.4}");
    }
    println!("peak level {peak:.4}");
    match rec.stop() {
        Ok(wav) => {
            println!("voiced take: {} bytes ({} ms)", wav.len(), (wav.len() - 44) / 32);
            match foxy_core::ModelConfig::from_env() {
                Some(cfg) => println!("heard: {}", foxy_voice::transcribe(&cfg, &wav, None)?),
                None => println!("no API key set; skipping transcription"),
            }
        }
        Err(e) if e.is::<foxy_voice::NoSpeech>() => println!("no speech heard (capture worked)"),
        Err(e) => return Err(e),
    }
    Ok(())
}
