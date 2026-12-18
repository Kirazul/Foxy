//! Foxy's voice: record the default microphone, trim silence, and turn speech into text on this PC.
//!
//! Capture uses waveIn (winmm) at 16 kHz mono 16-bit, in ~100 ms buffers on its own thread. Audio stays in memory
//! and is never written to disk. Transcription runs offline ([`local`]: sherpa-onnx, loaded at run time so
//! foxy.exe stays small): no key, no internet, nothing leaves the PC. [`EndOfSpeech`] tells when a hands-free take
//! is over, and [`wake`] listens for "Foxy" (and for the user starting to talk).

mod capture;
mod endpoint;
pub mod audio;
pub mod fetch;
pub mod keyword;
pub mod local;
pub mod models;
pub mod speak;
mod sherpa;
pub mod wake;
mod wav;

use anyhow::Result;

pub use capture::{Meter, Recorder};
pub use endpoint::{EARLY_AFTER, EndOfSpeech, MAX_TAKE, NOTHING_AFTER, PAUSE_LONG, PAUSE_SHORT, Verdict, pause_after, sounds_complete};

/// Sample rate of everything Foxy records.
pub const SAMPLE_RATE: u32 = 16_000;

/// Turn a WAV take into text on this PC (downloading the engine first if it is missing; see [`local::install`]).
pub fn transcribe(wav: &[u8]) -> Result<String> {
    local::transcribe(wav)
}

/// Get ready for a take that is starting: loads the offline model in the background. Cheap to call often.
pub fn warm_up() {
    local::warm_up();
}

/// The take had less than 250 ms of voiced audio, so there is nothing to transcribe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoSpeech;

impl std::fmt::Display for NoSpeech {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no speech heard")
    }
}

impl std::error::Error for NoSpeech {}
