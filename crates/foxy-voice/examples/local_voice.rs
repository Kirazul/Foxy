//! Offline speech-to-text, no key needed:
//!
//! `cargo run --release -p foxy-voice --example local_voice -- <file.wav>...` transcribes 16-bit PCM WAV files
//! (downloading the engine to %LOCALAPPDATA%\Foxy\voice first if it is not installed).
//!
//! `cargo run --release -p foxy-voice --example local_voice -- --fetch <dir>` downloads and verifies the pinned
//! engine and the wake word model into `<dir>` (scripts\build-release.ps1 uses this to fill the installer's `voice`
//! folder).
//!
//! `cargo run --release -p foxy-voice --example local_voice -- --model <id> <dir> [file.wav...]` downloads a
//! catalog model (see `foxy_voice::models::CATALOG`) into `<dir>` the way Settings does (cancelled once part-way
//! and resumed, to prove both), then transcribes the files with it.

use std::time::Instant;

use foxy_voice::local;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--fetch") {
        let dir = args.get(1).ok_or_else(|| anyhow::anyhow!("usage: local_voice --fetch <dir>"))?;
        return fetch(std::path::Path::new(dir));
    }
    if args.first().map(String::as_str) == Some("--model") {
        let (Some(id), Some(dir)) = (args.get(1), args.get(2)) else { anyhow::bail!("usage: local_voice --model <id> <dir> [file.wav...]") };
        return model(id, std::path::Path::new(dir), &args[3..]);
    }
    if args.is_empty() {
        anyhow::bail!("usage: local_voice <file.wav>... | --fetch <dir>");
    }
    let dir = local::install(&mut progress())?;
    eprintln!("engine: {}", dir.display());
    let started = Instant::now();
    eprintln!("model loaded in {} ms", local::load()?.as_millis());
    for path in &args {
        let wav = std::fs::read(path)?;
        let t = Instant::now();
        let text = local::transcribe(&wav)?;
        let audio_ms = (wav.len().saturating_sub(44) as u128 * 1000) / 32_000;
        println!("{text}");
        eprintln!("({path}: ~{audio_ms} ms of 16 kHz audio, transcribed in {} ms)", t.elapsed().as_millis());
    }
    eprintln!("total {} ms", started.elapsed().as_millis());
    Ok(())
}

fn fetch(dir: &std::path::Path) -> anyhow::Result<()> {
    if local::is_complete(dir) && foxy_voice::wake::has_model(dir) {
        eprintln!("{} already holds the verified engine", dir.display());
        return Ok(());
    }
    let mb = (local::download_size() + foxy_voice::wake::download_size()) as f64 / 1e6;
    eprintln!("fetching up to {mb:.0} MB into {}", dir.display());
    local::install_into(dir, &mut progress())?;
    eprintln!("done");
    Ok(())
}

fn model(id: &str, dir: &std::path::Path, wavs: &[String]) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let m = foxy_voice::models::by_id(id).ok_or_else(|| anyhow::anyhow!("no model {id}"))?;
    eprintln!("{} ({:.1} MB) into {}", m.name, m.download_bytes() as f64 / 1e6, dir.display());
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let first = foxy_voice::models::download_into(m, dir, &mut |done, _| cancel.store(done > 3_000_000, Ordering::Relaxed), &cancel);
    match first {
        Err(e) if e.is::<foxy_voice::fetch::Cancelled>() => eprintln!("cancelled part-way as asked ({e})"),
        other => eprintln!("first try: {other:?}"),
    }
    cancel.store(false, Ordering::Relaxed);
    foxy_voice::models::download_into(m, dir, &mut progress(), &cancel)?;
    eprintln!("downloaded and verified in {:.1} s", started.elapsed().as_secs_f32());
    for path in wavs {
        let (samples, rate) = decode(&std::fs::read(path)?)?;
        let t = Instant::now();
        let text = local::transcribe_with(m, dir, &samples, rate)?;
        println!("{text}");
        eprintln!("({path}: transcribed in {} ms)", t.elapsed().as_millis());
    }
    Ok(())
}

/// 16-bit mono PCM WAV → samples and rate.
fn decode(b: &[u8]) -> anyhow::Result<(Vec<i16>, u32)> {
    let rate = u32::from_le_bytes(b.get(24..28).ok_or_else(|| anyhow::anyhow!("not a WAV"))?.try_into()?);
    let data = b.windows(4).position(|w| w == b"data").ok_or_else(|| anyhow::anyhow!("no data chunk"))? + 8;
    Ok((b[data..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect(), rate))
}

/// Prints a line every 10%.
fn progress() -> impl FnMut(u64, u64) {
    let mut last = u64::MAX;
    move |done, total| {
        let pct = done * 100 / total.max(1);
        if pct / 10 != last / 10 || last == u64::MAX {
            last = pct;
            eprintln!("  {pct}% ({:.1} of {:.1} MB)", done as f64 / 1e6, total as f64 / 1e6);
        }
    }
}
