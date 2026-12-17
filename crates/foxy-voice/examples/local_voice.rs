//! Offline speech-to-text, no key needed:
//!
//! `cargo run --release -p foxy-voice --example local_voice -- <file.wav>...` transcribes 16-bit PCM WAV files
//! (downloading the engine to %LOCALAPPDATA%\Foxy\voice first if it is not installed).
//!
//! `cargo run --release -p foxy-voice --example local_voice -- --fetch <dir>` downloads and verifies the pinned
//! engine and the wake word model into `<dir>` (scripts\build-release.ps1 uses this to fill the installer's `voice`
//! folder).

use std::time::Instant;

use foxy_voice::local;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--fetch") {
        let dir = args.get(1).ok_or_else(|| anyhow::anyhow!("usage: local_voice --fetch <dir>"))?;
        return fetch(std::path::Path::new(dir));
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
