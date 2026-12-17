//! Speech-to-text through an OpenAI-compatible `/audio/transcriptions` endpoint (Groq by default).

use std::time::Duration;

use anyhow::{Context, Result, bail};
use foxy_core::{ModelConfig, clip};
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// Longest prompt sent as a hint (app and window names on screen, used as hotwords).
const MAX_HINT_CHARS: usize = 200;

fn agent() -> Agent {
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .user_agent(foxy_core::USER_AGENT)
        .build()
        .into()
}

/// Turn a WAV take into text. `hint` is a short prompt (e.g. app names on screen) that biases spelling.
/// Errors carry the HTTP status and a short body, never the API key.
pub fn transcribe(cfg: &ModelConfig, wav: &[u8], hint: Option<&str>) -> Result<String> {
    let boundary = format!("foxy-{:016x}", boundary_seed());
    let mut fields: Vec<(&str, String)> = vec![
        ("model", cfg.stt_model.clone()),
        ("response_format", "json".into()),
        ("temperature", "0".into()),
    ];
    if let Some(h) = hint.map(str::trim).filter(|h| !h.is_empty()) {
        fields.push(("prompt", h.chars().take(MAX_HINT_CHARS).collect()));
    }
    let body = multipart(&boundary, &fields, wav);

    let url = format!("{}/audio/transcriptions", cfg.stt_base_url);
    let mut resp = agent()
        .post(&url)
        .header("Authorization", &format!("Bearer {}", cfg.stt_api_key))
        .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| anyhow::anyhow!("transcription request to {url} failed: {}", redact(&e.to_string(), cfg)))?;
    let status = resp.status();
    let text = resp.body_mut().read_to_string().context("reading the transcription response")?;
    if !status.is_success() {
        bail!("transcription failed: HTTP {}: {}", status.as_u16(), clip(&redact(&text, cfg), 300));
    }
    let v: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("transcription reply is not JSON: {}", clip(&text, 200)))?;
    match v.get("text").and_then(|t| t.as_str()) {
        Some(t) => Ok(t.trim().to_string()),
        None => bail!("transcription reply has no text: {}", clip(&text, 200)),
    }
}

/// Never let the key reach an error message, even if a server echoes it.
fn redact(s: &str, cfg: &ModelConfig) -> String {
    let mut out = s.to_string();
    for key in [&cfg.api_key, &cfg.stt_api_key] {
        if key.len() >= 8 {
            out = out.replace(key.as_str(), "***");
        }
    }
    out
}

fn boundary_seed() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    t ^ (std::process::id() as u64).rotate_left(32)
}

fn multipart(boundary: &str, fields: &[(&str, String)], wav: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(wav.len() + 1024);
    for (name, value) in fields {
        b.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    }
    b.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    b.extend_from_slice(wav);
    b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_layout() {
        let body = multipart("XYZ", &[("model", "m".into())], b"RIFFdata");
        let s = String::from_utf8_lossy(&body);
        assert!(s.starts_with("--XYZ\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm\r\n"));
        assert!(s.contains("filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFdata\r\n--XYZ--\r\n"));
    }

    #[test]
    fn key_is_redacted() {
        let cfg = ModelConfig {
            base_url: "x".into(),
            model: "m".into(),
            stt_model: "s".into(),
            api_key: "secret-key-123".into(),
            stt_base_url: "x".into(),
            stt_api_key: "secret-stt-456".into(),
            api_style: String::new(),
        };
        assert_eq!(redact("bad key secret-key-123!", &cfg), "bad key ***!");
    }
}
