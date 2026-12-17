//! WAV encoding and decoding, and a small energy-based voice activity detector.

use anyhow::{Result, bail};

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

/// Mono samples and sample rate from a 16-bit PCM WAV file (several channels are averaged).
pub(crate) fn decode(bytes: &[u8]) -> Result<(Vec<i16>, u32)> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("not a WAV file");
    }
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let (mut format, mut pos) = (None, 12usize);
    while pos + 8 <= bytes.len() {
        let (id, len) = (&bytes[pos..pos + 4], u32_at(pos + 4) as usize);
        let body = pos + 8;
        let end = body.saturating_add(len).min(bytes.len());
        match id {
            b"fmt " if len >= 16 && end - body >= 16 => format = Some((u16_at(body), u16_at(body + 2), u32_at(body + 4), u16_at(body + 14))),
            b"data" => {
                let Some((tag, channels, rate, bits)) = format else { bail!("WAV data comes before its format") };
                // 1 = PCM, 0xFFFE = WAVE_FORMAT_EXTENSIBLE (PCM in practice for 16-bit files).
                if !(tag == 1 || tag == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                    bail!("only 16-bit PCM WAV is supported (format {tag}, {bits}-bit)");
                }
                let ch = channels as usize;
                let mono = bytes[body..end]
                    .chunks_exact(2 * ch)
                    .map(|frame| {
                        let sum: i32 = frame.as_chunks::<2>().0.iter().map(|&s| i32::from(i16::from_le_bytes(s))).sum();
                        (sum / ch as i32) as i16
                    })
                    .collect();
                return Ok((mono, rate));
            }
            _ => {}
        }
        pos = body.saturating_add(len + (len & 1)); // chunks are word-aligned
    }
    bail!("WAV file has no audio data")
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
    fn decode_round_trips_and_mixes_down() {
        let (s, rate) = decode(&encode(&[0, 1000, -1000, 32767])).unwrap();
        assert_eq!((s, rate), (vec![0, 1000, -1000, 32767], SAMPLE_RATE));

        // Stereo 44.1 kHz with an extra chunk before the data.
        let mut w = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        w.extend_from_slice(&16u32.to_le_bytes());
        for v in [1u16, 2] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(&44_100u32.to_le_bytes());
        w.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
        w.extend_from_slice(&4u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"LIST\x03\0\0\0abc\0");
        w.extend_from_slice(b"data");
        w.extend_from_slice(&8u32.to_le_bytes());
        for v in [100i16, 300, -50, -150] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(decode(&w).unwrap(), (vec![200, -100], 44_100));

        assert!(decode(b"not a wav").is_err());
        let mut float = encode(&[1, 2]);
        float[20] = 3; // IEEE float
        assert!(decode(&float).unwrap_err().to_string().contains("16-bit PCM"));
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
