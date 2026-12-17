//! Foxy's push-to-talk: record the default microphone, trim silence, and turn speech into text.
//!
//! Capture uses waveIn (winmm) at 16 kHz mono 16-bit, in ~100 ms buffers on its own thread. Audio stays in memory
//! and is never written to disk. Transcription runs offline on this PC by default ([`local`]: sherpa-onnx, loaded
//! at run time so foxy.exe stays small), or goes to an OpenAI-compatible endpoint (`/audio/transcriptions`).

mod capture;
mod fetch;
pub mod local;
mod sherpa;
mod stt;
mod wav;

use anyhow::Result;
use foxy_core::ModelConfig;

pub use capture::Recorder;

/// Sample rate of everything Foxy records.
pub const SAMPLE_RATE: u32 = 16_000;

/// Where a take is turned into text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// On this PC, with no key ([`local`]).
    Local,
    /// An OpenAI-compatible `/audio/transcriptions` endpoint.
    Http,
}

/// The backend `cfg` selects.
pub fn backend(cfg: &ModelConfig) -> Backend {
    if cfg.stt_is_local() { Backend::Local } else { Backend::Http }
}

/// Turn a WAV take into text. `hint` is a short prompt (e.g. app names on screen) that biases spelling; only the
/// cloud backend uses it. Errors never carry an API key.
pub fn transcribe(cfg: &ModelConfig, wav: &[u8], hint: Option<&str>) -> Result<String> {
    match backend(cfg) {
        Backend::Local => local::transcribe(wav),
        Backend::Http => stt::transcribe(cfg, wav, hint),
    }
}

/// Get ready for a take that is starting (loads the offline model in the background). Cheap to call often.
pub fn warm_up(cfg: &ModelConfig) {
    if backend(cfg) == Backend::Local {
        local::warm_up();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(stt_base_url: &str) -> ModelConfig {
        ModelConfig {
            base_url: "https://api.groq.com/openai/v1".into(),
            model: "m".into(),
            stt_model: "whisper-large-v3-turbo".into(),
            api_key: "k".into(),
            stt_base_url: stt_base_url.into(),
            stt_api_key: "k".into(),
            api_style: String::new(),
        }
    }

    #[test]
    fn backend_follows_the_voice_endpoint() {
        assert_eq!(backend(&cfg("local")), Backend::Local);
        assert_eq!(backend(&cfg(" LOCAL ")), Backend::Local);
        assert_eq!(backend(&cfg("https://api.groq.com/openai/v1")), Backend::Http);
        assert_eq!(backend(&cfg("https://localhost:8080/v1")), Backend::Http, "a local server is still HTTP");
        let default = ModelConfig::from_lookup(|k| (k == "FOXY_API_KEY").then(|| "sk".to_string())).unwrap();
        assert_eq!(backend(&default), Backend::Local, "offline is the default");
    }
}
