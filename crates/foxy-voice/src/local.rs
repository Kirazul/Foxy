//! Offline speech-to-text: NVIDIA's FastConformer (English, French, German, Spanish; punctuation and casing) run by
//! sherpa-onnx on the CPU. No key, no internet, and nothing leaves the PC.
//!
//! The engine (two DLLs and the int8 model, ~160 MB on disk) lives in a `voice` folder: next to foxy.exe when the
//! installer put it there, else `%LOCALAPPDATA%\Foxy\voice`, downloaded once on first use by a portable copy. It is
//! loaded when the user starts talking and freed after [`IDLE_UNLOAD`] without use, so an idle Foxy stays small.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};

use crate::fetch::{self, Artifact};
use crate::models::{self, VoiceModel};
use crate::sherpa::{self, Api, Recognizer};
use crate::wav;

/// What Settings and `foxy doctor` call the offline model.
pub const MODEL_NAME: &str = "NVIDIA FastConformer (English, French, German, Spanish)";
/// The default model's folder inside the voice folder (as named in its archive).
#[cfg(test)]
const MODEL_DIR: &str = "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8";
/// The loaded model is freed after this long without a take.
pub const IDLE_UNLOAD: Duration = Duration::from_secs(5 * 60);

/// sherpa-onnx's C API and ONNX Runtime: static CRT (no Visual C++ redistributable needed), no text-to-speech.
pub(crate) const RUNTIME: Artifact = Artifact {
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib.tar.bz2",
    sha256: "cb82aa455d4058ab68b64ba0db79f35aabc407c93b679608116555ea1b6a18ae",
    bytes: 8_477_986,
    keep: &[
        ("sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/sherpa-onnx-c-api.dll", sherpa::C_API_DLL),
        ("sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/onnxruntime.dll", sherpa::ONNXRUNTIME_DLL),
    ],
};

/// NVIDIA's stt_multilingual_fastconformer_hybrid_large_pc_blend_eu (114 M parameters, CC-BY-4.0), transducer
/// head, int8, as exported by the sherpa-onnx project.
pub(crate) const MODEL: Artifact = Artifact {
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8.tar.bz2",
    sha256: "69416bd0845a8c1e78a110e7a6434fcf94af0c0c905d4d4d288e42d7b013af74",
    bytes: 106_902_947,
    keep: &[
        (
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/encoder.int8.onnx",
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/encoder.int8.onnx",
        ),
        (
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/decoder.int8.onnx",
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/decoder.int8.onnx",
        ),
        (
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/joiner.int8.onnx",
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/joiner.int8.onnx",
        ),
        (
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/tokens.txt",
            "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8/tokens.txt",
        ),
    ],
};

const ARTIFACTS: [&Artifact; 2] = [&RUNTIME, &MODEL];

/// Bytes a first-use download fetches.
pub fn download_size() -> u64 {
    ARTIFACTS.iter().map(|a| a.bytes).sum()
}

/// The folders searched, in order: `voice` next to foxy.exe (installed), then `%LOCALAPPDATA%\Foxy\voice`.
pub fn folders() -> Vec<PathBuf> {
    let installed = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("voice")));
    installed.into_iter().chain(download_folder()).collect()
}

/// Where a portable Foxy downloads the engine.
pub fn download_folder() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Foxy\voice"))
}

/// `dir` holds the whole engine.
pub fn is_complete(dir: &Path) -> bool {
    ARTIFACTS.iter().all(|a| fetch::has_files(dir, a))
}

/// The folder the engine's runtime (the two DLLs) is in, if it is anywhere.
pub fn runtime_folder() -> Option<PathBuf> {
    folders().into_iter().find(|d| fetch::has_files(d, &RUNTIME))
}

/// The folder the engine's runtime is in, when it and the model in use ([`models::active`]) are both on this PC.
pub fn installed() -> Option<PathBuf> {
    if let Some(dir) = folders().into_iter().find(|d| is_complete(d))
        && (models::chosen().id == models::DEFAULT || !models::is_downloaded(models::chosen()))
    {
        return Some(dir);
    }
    let rt = runtime_folder()?;
    models::is_downloaded(models::active()).then_some(rt)
}

/// The name of the model in use, for Settings and `foxy doctor`.
pub fn active_model_name() -> &'static str {
    models::active().name
}

/// The engine's folder, downloading it first if needed. `progress(done, total)` reports download bytes.
pub fn install(progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf> {
    if let Some(dir) = installed() {
        return Ok(dir);
    }
    // One download at a time in this process (e.g. two quick takes on a first run).
    static BUSY: Mutex<()> = Mutex::new(());
    let _one = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(dir) = installed() {
        return Ok(dir);
    }
    let dir = download_folder().ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?;
    install_into(&dir, progress)?;
    Ok(dir)
}

/// Download whatever is missing into `dir`, the wake word model included (the release build fills the
/// installer's copy this way).
pub fn install_into(dir: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    fetch::install(dir, &[&RUNTIME, &MODEL, &crate::wake::MODEL], progress)
}

/// A path the C library can open: UTF-8, or the 8.3 short form when the path has non-ASCII characters (ONNX
/// Runtime builds differ in how they decode narrow paths; plain ASCII is always safe).
pub(crate) fn native_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if s.is_ascii() {
        return s;
    }
    short_path(p).unwrap_or(s)
}

fn short_path(p: &Path) -> Option<String> {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::core::HSTRING;
    let long = HSTRING::from(p.as_os_str());
    let mut buf = vec![0u16; 1024];
    // SAFETY: `long` is a valid wide string and `buf` a writable buffer of the length passed.
    let n = unsafe { GetShortPathNameW(&long, Some(&mut buf)) } as usize;
    (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n])).filter(|s| s.is_ascii())
}

/// The loaded model, shared by every take.
struct Engine {
    model: &'static str,
    dir: PathBuf,
    recognizer: Recognizer,
    last_used: Instant,
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
static REAPER: AtomicBool = AtomicBool::new(false);

fn engine() -> MutexGuard<'static, Option<Engine>> {
    ENGINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The C library, loaded once per process from the first folder used.
pub(crate) fn api(dir: &Path) -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| Api::load(dir).map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

/// Threads for one decode: enough to finish a short take fast, without taking over the PC.
fn threads() -> i32 {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4) as i32)
}

/// Drop the loaded model if it was loaded from `model_dir` (before its files are deleted).
pub(crate) fn forget(model_dir: &Path) {
    let mut slot = engine();
    if slot.as_ref().is_some_and(|e| models::by_id(e.model).is_some_and(|m| e.dir.join(m.dir) == model_dir)) {
        *slot = None;
    }
}

/// Load `model` (its files in the voice folder `dir`; the runtime from `runtime`) into `slot` unless it is
/// already there. Switching models frees the old one first.
fn ensure_loaded<'a>(slot: &'a mut Option<Engine>, runtime: &Path, model: &'static VoiceModel, dir: &Path) -> Result<&'a mut Engine> {
    if slot.as_ref().is_some_and(|e| e.dir != dir || e.model != model.id) {
        *slot = None;
    }
    if slot.is_none() {
        let api = api(runtime)?;
        let recognizer = models::with_files(model, dir, |files| Recognizer::new(api, files, threads()))?;
        *slot = Some(Engine { model: model.id, dir: dir.to_path_buf(), recognizer, last_used: Instant::now() });
        start_reaper();
    }
    slot.as_mut().ok_or_else(|| anyhow!("the offline voice model is not loaded"))
}

/// The runtime folder, the model in use and its voice folder, if all are on this PC.
fn ready() -> Option<(PathBuf, &'static VoiceModel, PathBuf)> {
    let runtime = installed()?;
    let model = models::active();
    let dir = models::folder_of(model)?;
    Some((runtime, model, dir))
}

/// Free the model once it has been idle for [`IDLE_UNLOAD`]. One background thread, only while a model is loaded.
fn start_reaper() {
    if REAPER.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("foxy-voice-unload".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(30));
            let mut slot = engine();
            if slot.as_ref().is_some_and(|e| e.last_used.elapsed() >= IDLE_UNLOAD) {
                *slot = None;
            }
            if slot.is_none() {
                REAPER.store(false, Ordering::SeqCst);
                return;
            }
        }
    });
    if spawned.is_err() {
        REAPER.store(false, Ordering::SeqCst);
    }
}

/// Load the model in the background if the engine is installed, so the take is transcribed the moment the user
/// lets go. Never downloads. Call it when recording starts.
pub fn warm_up() {
    let Some((runtime, model, dir)) = ready() else { return };
    let _ = std::thread::Builder::new().name("foxy-voice-load".into()).spawn(move || {
        let mut slot = engine();
        if let Ok(e) = ensure_loaded(&mut slot, &runtime, model, &dir) {
            e.last_used = Instant::now();
        }
    });
}

/// Load the model now (blocking) and report how long that took. For `foxy doctor`.
pub fn load() -> Result<Duration> {
    let (runtime, model, dir) = ready().ok_or_else(|| anyhow!("the offline voice engine is not installed"))?;
    let started = Instant::now();
    ensure_loaded(&mut engine(), &runtime, model, &dir)?;
    Ok(started.elapsed())
}

/// Transcribe a WAV take (16-bit PCM, any rate) on this PC, downloading the engine first if it is missing.
pub fn transcribe(wav_bytes: &[u8]) -> Result<String> {
    let (samples, rate) = wav::decode(wav_bytes)?;
    transcribe_samples(&samples, rate)
}

/// Transcribe mono 16-bit samples at `rate` Hz.
pub fn transcribe_samples(samples: &[i16], rate: u32) -> Result<String> {
    install(&mut |_, _| {})?;
    let (runtime, model, dir) = ready().ok_or_else(|| anyhow!("the offline voice engine is not installed"))?;
    let audio: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
    let mut slot = engine();
    let e = ensure_loaded(&mut slot, &runtime, model, &dir)?;
    let text = e.recognizer.transcribe(&audio, rate)?;
    e.last_used = Instant::now();
    Ok(text)
}

/// Transcribe with a given catalog model whose files are in the voice folder `dir` (the runtime from `dir` or the
/// usual folders). For trying a model before switching to it.
pub fn transcribe_with(model: &'static VoiceModel, dir: &Path, samples: &[i16], rate: u32) -> Result<String> {
    let runtime = if fetch::has_files(dir, &RUNTIME) { Some(dir.to_path_buf()) } else { runtime_folder() };
    let runtime = runtime.ok_or_else(|| anyhow!("the offline voice engine is not installed"))?;
    let audio: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
    let mut slot = engine();
    let e = ensure_loaded(&mut slot, &runtime, model, dir)?;
    let text = e.recognizer.transcribe(&audio, rate)?;
    e.last_used = Instant::now();
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifacts_place_files_where_the_loader_looks() {
        let runtime: Vec<&str> = RUNTIME.keep.iter().map(|(_, d)| *d).collect();
        assert_eq!(runtime, [sherpa::C_API_DLL, sherpa::ONNXRUNTIME_DLL]);
        let model: Vec<String> = MODEL.keep.iter().map(|(_, d)| d.to_string()).collect();
        let want: Vec<String> =
            ["encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"].iter().map(|f| format!("{MODEL_DIR}/{f}")).collect();
        assert_eq!(model, want);
        assert!(RUNTIME.url.contains(&format!("/v{}/", sherpa::VERSION)), "runtime matches the declared C API");
        for a in ARTIFACTS {
            assert!(a.url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/"));
            assert_eq!(a.sha256.len(), 64);
            assert!(a.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert!((100_000_000..150_000_000).contains(&download_size()));
    }

    #[test]
    fn installed_folder_wins_over_the_download_folder() {
        let f = folders();
        assert!(f[0].ends_with("voice") && f[0].parent() == std::env::current_exe().unwrap().parent());
        if let Some(d) = download_folder() {
            assert_eq!(f.last(), Some(&d));
            assert!(d.ends_with(r"Foxy\voice"));
        }
        assert!(!is_complete(Path::new(r"C:\definitely\not\here")));
    }

    #[test]
    fn ascii_paths_pass_through() {
        assert_eq!(native_path(Path::new(r"C:\Users\kira\voice\tokens.txt")), r"C:\Users\kira\voice\tokens.txt");
    }
}
