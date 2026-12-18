//! Foxy's sounds: short, soft chimes for the moments that matter (he starts listening, your words went out, a task
//! is done, he needs your OK, something failed or was stopped).
//!
//! Every sound is synthesised here, once, the first time it is needed: a few sine partials with a gentle FM shimmer,
//! a raised-cosine attack and an exponential decay, then DC removed, faded in and out to zero (no click) and
//! normalised to −6 dBFS. Each lasts at most 300 ms. They play through `PlaySound(SND_MEMORY | SND_ASYNC)` from a
//! thread of their own, so neither the UI nor the voice threads ever wait for the audio stack.
//!
//! On unless `FOXY_SOUNDS=0`; loudness from `FOXY_SOUND_VOLUME` (0–100, default [`DEFAULT_VOLUME`]).

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cue {
    /// The wake word was heard, or listening started: two quick rising notes.
    Listen,
    /// Listening ended and the request went out: a soft falling pop.
    Sent,
    /// A task is done: a rising three-note chime.
    Done,
    /// Foxy needs your OK: two gentle equal notes.
    Ask,
    /// A task failed or was stopped: a warm falling third.
    Error,
}

impl Cue {
    pub const ALL: [Cue; 5] = [Cue::Listen, Cue::Sent, Cue::Done, Cue::Ask, Cue::Error];

    fn name(self) -> &'static str {
        match self {
            Cue::Listen => "listen",
            Cue::Sent => "sent",
            Cue::Done => "done",
            Cue::Ask => "ask",
            Cue::Error => "error",
        }
    }
}

/// Samples per second of every sound.
pub const RATE: u32 = 44_100;
/// The longest a sound may last.
pub const MAX_SECONDS: f32 = 0.30;
/// Peak level of a sound at full volume: −6 dBFS.
pub const PEAK: f32 = 0.501;
/// The volume when `FOXY_SOUND_VOLUME` is not set.
pub const DEFAULT_VOLUME: u8 = 70;

/// One note of a chime.
#[derive(Clone, Copy)]
struct Note {
    /// Start, seconds.
    at: f32,
    /// Frequency at the start, and at the end (a glide), Hz.
    freq: f32,
    to: f32,
    /// Length, seconds.
    dur: f32,
    amp: f32,
    /// FM shimmer: modulator at `ratio` × the note, depth `index` (it fades faster than the note, like a bell).
    ratio: f32,
    index: f32,
}

const fn note(at: f32, freq: f32, dur: f32, amp: f32) -> Note {
    Note { at, freq, to: freq, dur, amp, ratio: 2.0, index: 0.6 }
}

fn score(cue: Cue) -> (Vec<Note>, f32) {
    match cue {
        // G5 then D6, overlapping: an "I'm here" lift.
        Cue::Listen => (vec![note(0.0, 784.0, 0.15, 0.8), note(0.065, 1174.7, 0.15, 0.9)], 0.22),
        // A short pop gliding down an octave-ish: off it goes.
        Cue::Sent => (vec![Note { to: 698.5, ratio: 1.0, index: 0.3, ..note(0.0, 1046.5, 0.12, 1.0) }], 0.13),
        // E5, A5, E6: a little fanfare.
        Cue::Done => (
            vec![
                Note { index: 0.8, ..note(0.0, 659.3, 0.16, 0.7) },
                Note { index: 0.8, ..note(0.07, 880.0, 0.16, 0.8) },
                Note { index: 0.9, ..note(0.14, 1318.5, 0.16, 0.9) },
            ],
            0.30,
        ),
        // A5 twice: a polite knock.
        Cue::Ask => (vec![note(0.0, 880.0, 0.13, 0.9), note(0.13, 880.0, 0.14, 0.9)], 0.28),
        // G4 down to E♭4, warm (no octave shimmer).
        Cue::Error => (
            vec![
                Note { ratio: 1.0, index: 0.9, ..note(0.0, 392.0, 0.16, 0.9) },
                Note { ratio: 1.0, index: 0.9, ..note(0.10, 311.1, 0.18, 1.0) },
            ],
            0.29,
        ),
    }
}

/// The sound for `cue` at full volume, as samples in −1..1 at [`RATE`].
pub fn synth(cue: Cue) -> Vec<f32> {
    let (notes, total) = score(cue);
    let n = (total.min(MAX_SECONDS) * RATE as f32) as usize;
    let mut out = vec![0f32; n];
    let tau = std::f32::consts::TAU;
    for nt in &notes {
        let start = (nt.at * RATE as f32) as usize;
        let len = ((nt.dur * RATE as f32) as usize).min(n.saturating_sub(start));
        let attack = 0.006 * RATE as f32;
        let mut phase = 0f32;
        let mut mphase = 0f32;
        for i in 0..len {
            let t = i as f32 / RATE as f32;
            let k = i as f32 / len as f32;
            // Exponential glide between the two frequencies.
            let f = nt.freq * (nt.to / nt.freq).powf(k);
            let env_a = if (i as f32) < attack { 0.5 - 0.5 * (std::f32::consts::PI * i as f32 / attack).cos() } else { 1.0 };
            // Decays to about 2% by the end of the note, and its last 15% eases into zero.
            let env_d = (-4.0 * t / nt.dur).exp();
            let tail = if k > 0.85 { 0.5 + 0.5 * (std::f32::consts::PI * (k - 0.85) / 0.15).cos() } else { 1.0 };
            let env = env_a * env_d * tail;
            let shimmer = nt.index * (-9.0 * t / nt.dur).exp();
            let s = (phase + shimmer * mphase.sin()).sin() + 0.18 * (2.0 * phase).sin() * env_d;
            out[start + i] += nt.amp * env * s;
            phase = (phase + tau * f / RATE as f32) % tau;
            mphase = (mphase + tau * f * nt.ratio / RATE as f32) % tau;
        }
    }
    finish(&mut out);
    out
}

/// Remove any DC, fade both ends to exactly zero, and bring the peak to [`PEAK`].
fn finish(x: &mut [f32]) {
    if x.is_empty() {
        return;
    }
    let mean = x.iter().sum::<f32>() / x.len() as f32;
    x.iter_mut().for_each(|s| *s -= mean);
    let fade = |ms: f32| ((ms / 1000.0 * RATE as f32) as usize).min(x.len() / 2).max(1);
    let (fin, fout) = (fade(3.0), fade(25.0));
    let n = x.len();
    for (i, s) in x[..fin].iter_mut().enumerate() {
        *s *= 0.5 - 0.5 * (std::f32::consts::PI * i as f32 / fin as f32).cos();
    }
    for i in 0..fout {
        let k = i as f32 / (fout - 1).max(1) as f32;
        x[n - fout + i] *= 0.5 + 0.5 * (std::f32::consts::PI * k).cos();
    }
    let peak = x.iter().fold(0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        x.iter_mut().for_each(|s| *s *= PEAK / peak);
    }
}

/// A mono 16-bit WAV of `samples` at [`RATE`], scaled by `gain` (0..1).
pub fn wav(samples: &[f32], gain: f32) -> Vec<u8> {
    let data = samples.len() * 2;
    let mut w = Vec::with_capacity(44 + data);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data as u32).to_le_bytes());
    for s in samples {
        let v = (s * gain.clamp(0.0, 1.0) * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        w.extend_from_slice(&v.to_le_bytes());
    }
    w
}

/// Loudness for a volume setting (0–100): a perceptual (squared) curve, so the low end of the slider is usable.
pub fn gain(volume: u8) -> f32 {
    let v = f32::from(volume.min(100)) / 100.0;
    v * v
}

/// Sounds are on (`FOXY_SOUNDS` is not "0"/"off"/"false"/"no").
pub fn enabled() -> bool {
    enabled_from(std::env::var("FOXY_SOUNDS").ok().as_deref())
}

pub fn enabled_from(v: Option<&str>) -> bool {
    !matches!(v.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// The volume setting (`FOXY_SOUND_VOLUME`, 0–100).
pub fn volume() -> u8 {
    volume_from(std::env::var("FOXY_SOUND_VOLUME").ok().as_deref())
}

pub fn volume_from(v: Option<&str>) -> u8 {
    v.and_then(|v| v.trim().trim_end_matches('%').parse::<u32>().ok()).map_or(DEFAULT_VOLUME, |v| v.min(100) as u8)
}

/// Play `cue` now if sounds are on (never blocks).
pub fn play(cue: Cue) {
    if enabled() {
        play_at(cue, volume());
    }
}

/// Play `cue` at `volume` (0–100) whatever the setting (Settings previews the volume this way).
pub fn play_at(cue: Cue, volume: u8) {
    if volume == 0 {
        return;
    }
    if let Some(tx) = player() {
        let _ = tx.send((cue, volume));
    }
}

/// The player thread: renders on first use (cached per cue and volume step) and hands the bytes to PlaySound.
fn player() -> Option<&'static Sender<(Cue, u8)>> {
    static TX: OnceLock<Option<Sender<(Cue, u8)>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(Cue, u8)>();
        let spawned = std::thread::Builder::new().name("foxy-sound".into()).spawn(move || {
            // Bytes PlaySound may still be reading stay alive for the life of the process (a few KB each).
            let mut cache: HashMap<(Cue, u8), Arc<Vec<u8>>> = HashMap::new();
            for (cue, vol) in rx {
                let step = vol.min(100) / 5 * 5;
                let bytes = cache.entry((cue, step)).or_insert_with(|| Arc::new(wav(&synth(cue), gain(step.max(5))))).clone();
                play_bytes(&bytes);
            }
        });
        spawned.ok().map(|_| tx)
    })
    .as_ref()
}

fn play_bytes(bytes: &[u8]) {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    // SAFETY: with SND_MEMORY the "name" is a pointer to a complete WAV image, which stays alive for the life of
    // the process (it is never removed from the player's cache), so the asynchronous playback can keep reading it.
    unsafe {
        let _ = PlaySoundW(windows::core::PCWSTR(bytes.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

/// Write every sound as `<dir>/<name>.wav` at full volume (for listening to them and checking the waveforms).
pub fn render_all(dir: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    std::fs::create_dir_all(dir)?;
    Cue::ALL
        .iter()
        .map(|&c| {
            let p = dir.join(format!("{}.wav", c.name()));
            std::fs::write(&p, wav(&synth(c), 1.0)).map(|_| p)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_short_centred_faded_and_at_minus_six_dbfs() {
        for cue in Cue::ALL {
            let x = synth(cue);
            let secs = x.len() as f32 / RATE as f32;
            assert!(secs > 0.08 && secs <= MAX_SECONDS + 1e-3, "{cue:?}: {secs} s");
            let mean = x.iter().sum::<f32>() / x.len() as f32;
            assert!(mean.abs() < 1e-3, "{cue:?}: DC offset {mean}");
            let peak = x.iter().fold(0f32, |m, s| m.max(s.abs()));
            let db = 20.0 * peak.log10();
            assert!((db + 6.0).abs() < 0.2, "{cue:?}: peak {db:.2} dBFS");
            // Starts and ends at silence, rising and falling smoothly over the first and last milliseconds.
            assert!(x[0].abs() < 1e-4 && x[x.len() - 1].abs() < 1e-4, "{cue:?}: ends not at zero");
            let ms = |m: usize| RATE as usize * m / 1000;
            let head = x[..ms(1)].iter().fold(0f32, |m, s| m.max(s.abs()));
            let tail = x[x.len() - ms(2)..].iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!(head < 0.25 * PEAK, "{cue:?}: no fade-in ({head})");
            assert!(tail < 0.05 * PEAK, "{cue:?}: no fade-out ({tail})");
            // No clicks: no jump between neighbouring samples beyond what the highest partial can make.
            let jump = x.windows(2).fold(0f32, |m, w| m.max((w[1] - w[0]).abs()));
            assert!(jump < 0.3, "{cue:?}: a {jump} jump between samples");
        }
    }

    #[test]
    fn sounds_differ() {
        let all: Vec<Vec<f32>> = Cue::ALL.iter().map(|&c| synth(c)).collect();
        for i in 0..all.len() {
            for j in i + 1..all.len() {
                assert_ne!(all[i], all[j]);
            }
        }
    }

    #[test]
    fn wav_header_and_volume() {
        let x = synth(Cue::Done);
        let w = wav(&x, 1.0);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), RATE);
        assert_eq!(w.len(), 44 + x.len() * 2);
        let quiet = wav(&x, gain(50));
        let peak = |b: &[u8]| b[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap();
        assert!(peak(&quiet) < peak(&w) / 3, "half volume is a quarter of the level");
        assert_eq!(gain(0), 0.0);
        assert_eq!(gain(100), 1.0);
    }

    #[test]
    fn settings_parse() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("1")));
        assert!(!enabled_from(Some("0")));
        assert!(!enabled_from(Some(" Off ")));
        assert_eq!(volume_from(None), DEFAULT_VOLUME);
        assert_eq!(volume_from(Some("35")), 35);
        assert_eq!(volume_from(Some("250")), 100);
        assert_eq!(volume_from(Some("60%")), 60);
        assert_eq!(volume_from(Some("loud")), DEFAULT_VOLUME);
    }
}
