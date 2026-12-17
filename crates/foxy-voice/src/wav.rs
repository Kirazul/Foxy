//! WAV encoding and a small energy-based voice activity detector.

use crate::{NoSpeech, SAMPLE_RATE};

/// VAD frame length: 20 ms.
const FRAME: usize = SAMPLE_RATE as usize / 50;
/// Silence kept before the first and after the last voiced frame.
const PAD_FRAMES: usize = 10; // 200 ms
/// Less voiced audio than this is "no speech".
const MIN_VOICED_FRAMES: usize = 13; // 260 ms, i.e. at least 250 ms
/// Absolute floor for "voiced" (about -42 dBFS), so a silent room never counts as speech.
const ABS_THRESHOLD: f32 = 0.008;

/// Root mean square of 16-bit samples, normalised to 0..1.
pub(crate) fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    ((sum / samples.len() as f64).sqrt() / 32768.0) as f32
}

/// Cut leading and trailing silence, keeping 200 ms of padding. Fails with [`NoSpeech`] when there is less
/// than 250 ms of voiced audio.
pub(crate) fn trim_silence(samples: &[i16]) -> Result<&[i16], NoSpeech> {
    let energies: Vec<f32> = samples.chunks(FRAME).map(rms).collect();
    if energies.is_empty() {
        return Err(NoSpeech);
    }
    // Noise floor: the 20th percentile of frame energy. Speech must stand well above it.
    let mut sorted = energies.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 5];
    let threshold = (floor * 3.0).max(ABS_THRESHOLD);
    let voiced: Vec<bool> = energies.iter().map(|&e| e > threshold).collect();
    if voiced.iter().filter(|&&v| v).count() < MIN_VOICED_FRAMES {
        return Err(NoSpeech);
    }
    let first = voiced.iter().position(|&v| v).unwrap_or(0);
    let last = voiced.iter().rposition(|&v| v).unwrap_or(voiced.len() - 1);
    let start = first.saturating_sub(PAD_FRAMES) * FRAME;
    let end = ((last + 1 + PAD_FRAMES) * FRAME).min(samples.len());
    Ok(&samples[start..end])
}

/// A complete 16 kHz mono 16-bit PCM WAV file.
pub(crate) fn encode(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: usize, amp: f32) -> Vec<i16> {
        let n = SAMPLE_RATE as usize * ms / 1000;
        (0..n).map(|i| ((i as f32 * 0.2).sin() * amp * 32767.0) as i16).collect()
    }

    fn noise(ms: usize, amp: i16) -> Vec<i16> {
        let n = SAMPLE_RATE as usize * ms / 1000;
        let mut x: u32 = 12345;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                ((x >> 16) as i16) % amp.max(1)
            })
            .collect()
    }

    #[test]
    fn wav_header_is_valid() {
        let w = encode(&[0, 1, -1]);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 6);
        assert_eq!(w.len(), 44 + 6);
    }

    #[test]
    fn silence_is_no_speech() {
        assert_eq!(trim_silence(&noise(2000, 40)), Err(NoSpeech));
        assert_eq!(trim_silence(&[]), Err(NoSpeech));
    }

    #[test]
    fn short_blip_is_no_speech() {
        let mut s = noise(1000, 40);
        s.extend(tone(100, 0.3));
        s.extend(noise(1000, 40));
        assert_eq!(trim_silence(&s), Err(NoSpeech));
    }

    #[test]
    fn speech_is_trimmed_with_padding() {
        let mut s = noise(1000, 40);
        s.extend(tone(600, 0.3));
        s.extend(noise(1000, 40));
        let t = trim_silence(&s).expect("speech");
        let ms = t.len() * 1000 / SAMPLE_RATE as usize;
        // 600 ms of speech plus up to 200 ms of padding on each side.
        assert!((600..=1060).contains(&ms), "kept {ms} ms");
    }
}
