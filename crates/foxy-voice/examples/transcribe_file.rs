//! Transcribe a WAV file: `cargo run -p foxy-voice --example transcribe_file -- <file.wav> [hint]`.
//! Needs FOXY_API_KEY or GROQ_API_KEY in the environment.

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or_else(|| anyhow::anyhow!("usage: transcribe_file <file.wav> [hint]"))?;
    let hint = args.next();
    let cfg = foxy_core::ModelConfig::from_env().ok_or_else(|| anyhow::anyhow!("set GROQ_API_KEY or FOXY_API_KEY"))?;
    let wav = std::fs::read(&path)?;
    let started = std::time::Instant::now();
    let text = foxy_voice::transcribe(&cfg, &wav, hint.as_deref())?;
    println!("{text}");
    eprintln!("({} bytes, {} ms, model {})", wav.len(), started.elapsed().as_millis(), cfg.stt_model);
    Ok(())
}
