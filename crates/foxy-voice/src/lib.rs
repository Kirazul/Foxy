//! Foxy's push-to-talk: record the default microphone, trim silence, and turn speech into text.
//!
//! Capture uses waveIn (winmm) at 16 kHz mono 16-bit, in ~100 ms buffers on its own thread. Audio stays in memory
//! and is never written to disk. Transcription goes to the configured OpenAI-compatible endpoint
//! (`/audio/transcriptions`, Groq by default).

mod capture;
mod stt;
mod wav;

pub use capture::Recorder;
pub use stt::transcribe;

/// Sample rate of everything Foxy records.
pub const SAMPLE_RATE: u32 = 16_000;

/// The take had less than 250 ms of voiced audio, so there is nothing to transcribe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoSpeech;

impl std::fmt::Display for NoSpeech {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no speech heard")
    }
}

impl std::error::Error for NoSpeech {}
