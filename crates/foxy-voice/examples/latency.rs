//! How fast a hands-free take goes out once the user stops talking:
//!
//! `cargo run --release -p foxy-voice --example latency -- <file.wav>...` plays each 16 kHz mono 16-bit WAV, then
//! 3 s of quiet room noise, through the end-of-speech detection in 100 ms buffers (as the recorder delivers them),
//! and transcribes the take with the offline engine. It prints the pause that ended the take, the transcription
//! time, and their sum: the time from the last word to the words being sent (with the chat closed they go out at
//! once).

use std::time::{Duration, Instant};

use foxy_voice::{EndOfSpeech, Verdict, local, wake};

const RATE: usize = 16_000;
const BUF: usize = RATE / 10;

fn main() -> anyhow::Result<()> {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        anyhow::bail!("usage: latency <file.wav>...");
    }
    println!("model loaded in {} ms (once, while the user talks)", local::load()?.as_millis());
    let mut totals = Vec::new();
    for path in &files {
        let mut samples = read_wav(&std::fs::read(path)?)?;
        // A quiet room after the last word: soft noise around -50 dBFS.
        let mut seed = 0x2545_f491_u32;
        samples.extend((0..RATE * 3).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 200) as i16 - 100
        }));
        let mut end = EndOfSpeech::new();
        let mut done = None;
        for (i, chunk) in samples.chunks(BUF).enumerate() {
            let at = Duration::from_millis(100 * (i as u64 + 1));
            if end.update(at, rms(chunk)) == Verdict::Done {
                done = Some((i + 1, end.silence(at)));
                break;
            }
        }
        let Some((bufs, pause)) = done else {
            println!("{path}: the take never ended");
            continue;
        };
        let take = &samples[..(bufs * BUF).min(samples.len())];
        let t = Instant::now();
        let text = wake::strip_wake_word(&local::transcribe_samples(take, RATE as u32)?);
        let asr = t.elapsed();
        let total = pause + asr;
        totals.push(total);
        let name = std::path::Path::new(path).file_name().unwrap_or_default().to_string_lossy();
        println!(
            "{name}: pause {} ms + transcription {} ms = {} ms from the last word to sent  \"{text}\"",
            pause.as_millis(),
            asr.as_millis(),
            total.as_millis()
        );
    }
    if !totals.is_empty() {
        let avg = totals.iter().sum::<Duration>() / totals.len() as u32;
        println!("average {} ms (+ up to 50 ms for the level watcher's polling)", avg.as_millis());
    }
    Ok(())
}

fn rms(s: &[i16]) -> f32 {
    let sum: f64 = s.iter().map(|&x| (f64::from(x) / 32768.0).powi(2)).sum();
    (sum / s.len().max(1) as f64).sqrt() as f32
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
