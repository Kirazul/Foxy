//! The wake word, measured:
//!
//! `cargo run --release -p foxy-voice --example wake -- <file.wav>...` runs the spotter over 16 kHz mono 16-bit
//! WAV files, prints where it heard "Foxy" or speech, and how much CPU the model takes per second of audio (gated,
//! and always on).
//!
//! `cargo run --release -p foxy-voice --example wake -- --live <seconds>` listens to the microphone and prints
//! what it hears; measure its CPU and memory from outside (e.g. `Get-Process wake`).

use std::time::{Duration, Instant};

use foxy_voice::wake::{self, Detector, Heard, Listener};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !wake::installed() {
        eprintln!("fetching the wake word model ({:.1} MB)…", wake::download_size() as f64 / 1e6);
        wake::install(&mut |_, _| {})?;
    }
    if args.first().map(String::as_str) == Some("--live") {
        let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(30);
        let started = Instant::now();
        let _listener = Listener::start(move |h| {
            let what = match h {
                Heard::Wake(a) => format!("WAKE (pre-roll {} ms)", a.len() / 16),
                Heard::Speech(a) => format!("speech (pre-roll {} ms)", a.len() / 16),
                Heard::Onset => "onset".into(),
                Heard::Quiet => "quiet".into(),
            };
            println!("{:6.1} s  {what}", started.elapsed().as_secs_f32());
        })?;
        println!("listening for {secs} s (pid {})", std::process::id());
        std::thread::sleep(Duration::from_secs(secs));
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--grid") {
        return grid(&args[1..]);
    }
    if args.is_empty() {
        anyhow::bail!("usage: wake <file.wav>... | --live <seconds> | --grid <file.wav>...");
    }
    for path in &args {
        let samples = read_wav(&std::fs::read(path)?)?;
        let audio_s = samples.len() as f32 / 16_000.0;
        for always in [false, true] {
            let mut d = Detector::new()?;
            if always {
                d = d.always_on();
            }
            let (mut spent, mut awake, mut heard) = (Duration::ZERO, 0usize, Vec::new());
            // 50 ms buffers, as the microphone delivers them.
            for (i, chunk) in samples.chunks(800).enumerate() {
                let at = (i + 1) * 50;
                let t = Instant::now();
                let h = d.push(chunk);
                spent += t.elapsed();
                awake += usize::from(d.awake());
                match h {
                    Some(Heard::Wake(_)) => heard.push(format!("WAKE@{at}ms")),
                    Some(Heard::Speech(_)) => heard.push(format!("speech@{at}ms")),
                    Some(Heard::Onset) => heard.push(format!("onset@{at}ms")),
                    Some(Heard::Quiet) => heard.push(format!("quiet@{at}ms")),
                    None => {}
                }
            }
            let mode = if always { "always on" } else { "gated    " };
            println!(
                "{path} [{mode}] {audio_s:5.1} s audio, model awake {:3.0}%, {:5.2}% of one core  {}",
                awake as f32 * 5.0 / audio_s,
                spent.as_secs_f32() * 100.0 / audio_s,
                heard.join(" ")
            );
        }
    }
    Ok(())
}

/// For each threshold and boost: which files woke Foxy (file names starting with `pos` should, others not).
fn grid(files: &[String]) -> anyhow::Result<()> {
    let clips: Vec<(String, Vec<i16>)> = files
        .iter()
        .map(|f| Ok((std::path::Path::new(f).file_stem().unwrap_or_default().to_string_lossy().into_owned(), read_wav(&std::fs::read(f)?)?)))
        .collect::<anyhow::Result<_>>()?;
    for threshold in [0.1f32, 0.15, 0.2, 0.25, 0.3, 0.35, 0.4, 0.5] {
        for score in [1.0f32, 1.5, 2.0, 3.0] {
            let (mut hits, mut misses, mut false_alarms) = (0, Vec::new(), Vec::new());
            for (name, samples) in &clips {
                let mut d = Detector::tuned(threshold, score)?;
                let woke = samples.chunks(1600).any(|c| matches!(d.push(c), Some(Heard::Wake(_))));
                match (name.starts_with("pos"), woke) {
                    (true, true) => hits += 1,
                    (true, false) => misses.push(name.clone()),
                    (false, true) => false_alarms.push(name.clone()),
                    (false, false) => {}
                }
            }
            println!(
                "threshold {threshold:.2} boost {score:.1}: {hits} caught, missed [{}], false alarms [{}]",
                misses.join(" "),
                false_alarms.join(" ")
            );
        }
    }
    Ok(())
}

/// The samples of a 16-bit PCM WAV (the `data` chunk).
fn read_wav(b: &[u8]) -> anyhow::Result<Vec<i16>> {
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into()?) as usize;
        if &b[i..i + 4] == b"data" {
            let data = &b[i + 8..(i + 8 + len).min(b.len())];
            return Ok(data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect());
        }
        i += 8 + len + (len & 1);
    }
    anyhow::bail!("no data chunk")
}
