//! The offline speech models Foxy can use: a small pinned catalog of sherpa-onnx exports (official GitHub
//! release assets, each with the SHA-256 GitHub publishes for it), which the user can download, switch between
//! and delete from Settings › Voice. Nothing here ever talks to a cloud speech service.
//!
//! The chosen model is `FOXY_VOICE_MODEL` (an id from [`CATALOG`]); when it is missing or not downloaded the
//! default FastConformer is used, so voice keeps working whatever the setting says.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{Result, anyhow, bail};

use crate::fetch::{self, Artifact};
use crate::local;
use crate::sherpa::{ModelFiles, MoonshineFiles, TransducerFiles};

/// How a model is built (which files the loader hands to sherpa-onnx).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    /// NeMo transducer: encoder, decoder, joiner, tokens.
    Transducer,
    /// Moonshine v2: encoder and merged decoder (.ort), tokens.
    Moonshine,
}

/// How quickly a model turns a take into text on a typical laptop CPU, relative to the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Fastest,
    Fast,
    Slower,
}

/// One model of the catalog.
pub struct VoiceModel {
    /// Stable id, saved as `FOXY_VOICE_MODEL`.
    pub id: &'static str,
    /// Display name (a product name: not translated).
    pub name: &'static str,
    /// Languages it understands, as ISO 639-1 codes.
    pub languages: &'static [&'static str],
    pub speed: Speed,
    pub arch: Arch,
    /// Its folder inside the voice folder (as named in its archive).
    pub(crate) dir: &'static str,
    pub(crate) artifact: Artifact,
}

impl VoiceModel {
    /// Bytes to download.
    pub fn download_bytes(&self) -> u64 {
        self.artifact.bytes
    }

    /// The model's files under `voice`, as the loader wants them.
    fn paths(&self, voice: &Path) -> Vec<PathBuf> {
        self.artifact.keep.iter().map(|(_, dest)| voice.join(dest)).collect()
    }
}

/// The default: what the installer ships and a portable copy downloads on first use.
pub const DEFAULT: &str = "fastconformer";

const FC: &str = "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8";
const PK: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
const MS: &str = "sherpa-onnx-moonshine-tiny-en-quantized-2026-02-27";

macro_rules! keep {
    ($dir:expr, $($f:literal),+) => {
        &[$((concat!($dir, "/", $f), concat!($dir, "/", $f))),+]
    };
}

/// Every model Foxy offers, default first.
pub static CATALOG: [VoiceModel; 3] = [
    // NVIDIA stt_multilingual_fastconformer_hybrid_large_pc_blend_eu (114 M parameters, CC-BY-4.0).
    VoiceModel {
        id: DEFAULT,
        name: "NVIDIA FastConformer",
        languages: &["en", "fr", "de", "es"],
        speed: Speed::Fast,
        arch: Arch::Transducer,
        dir: FC,
        artifact: Artifact {
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8.tar.bz2",
            sha256: "69416bd0845a8c1e78a110e7a6434fcf94af0c0c905d4d4d288e42d7b013af74",
            bytes: 106_902_947,
            keep: keep!(
                "sherpa-onnx-nemo-fast-conformer-transducer-en-de-es-fr-14288-int8",
                "encoder.int8.onnx",
                "decoder.int8.onnx",
                "joiner.int8.onnx",
                "tokens.txt"
            ),
        },
    },
    // NVIDIA parakeet-tdt-0.6b-v3 (600 M parameters, CC-BY-4.0): 25 European languages.
    VoiceModel {
        id: "parakeet-v3",
        name: "NVIDIA Parakeet TDT v3",
        languages: &[
            "bg", "hr", "cs", "da", "nl", "en", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt", "mt", "pl", "pt",
            "ro", "sk", "sl", "es", "sv", "ru", "uk",
        ],
        speed: Speed::Slower,
        arch: Arch::Transducer,
        dir: PK,
        artifact: Artifact {
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2",
            sha256: "a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1",
            bytes: 488_251_891,
            keep: keep!("sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8", "encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"),
        },
    },
    // Useful Sensors Moonshine tiny v2, quantized (27 M parameters, MIT): English only, the quickest.
    VoiceModel {
        id: "moonshine-tiny",
        name: "Moonshine Tiny",
        languages: &["en"],
        speed: Speed::Fastest,
        arch: Arch::Moonshine,
        dir: MS,
        artifact: Artifact {
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-moonshine-tiny-en-quantized-2026-02-27.tar.bz2",
            sha256: "9ec31b342d8fa3240c3b81b8f82e1cf7e3ac467c93ca5a999b741d5887164f8d",
            bytes: 29_858_559,
            keep: keep!("sherpa-onnx-moonshine-tiny-en-quantized-2026-02-27", "encoder_model.ort", "decoder_model_merged.ort", "tokens.txt"),
        },
    },
];

/// The model with this id.
pub fn by_id(id: &str) -> Option<&'static VoiceModel> {
    CATALOG.iter().find(|m| m.id.eq_ignore_ascii_case(id.trim()))
}

/// The default model.
pub fn default_model() -> &'static VoiceModel {
    &CATALOG[0]
}

/// The chosen model (`FOXY_VOICE_MODEL`), whether or not it is downloaded.
pub fn chosen() -> &'static VoiceModel {
    chosen_from(std::env::var("FOXY_VOICE_MODEL").ok().as_deref())
}

pub fn chosen_from(v: Option<&str>) -> &'static VoiceModel {
    v.and_then(by_id).unwrap_or_else(default_model)
}

/// The voice folder holding `m`, if any does.
pub fn folder_of(m: &VoiceModel) -> Option<PathBuf> {
    local::folders().into_iter().find(|d| fetch::has_files(d, &m.artifact))
}

/// `m` is on this PC.
pub fn is_downloaded(m: &VoiceModel) -> bool {
    folder_of(m).is_some()
}

/// `m` came with the installer (next to foxy.exe): it can't be deleted from Settings.
pub fn is_bundled(m: &VoiceModel) -> bool {
    let installed = local::folders().into_iter().next();
    installed.is_some_and(|d| Some(&d) != local::download_folder().as_ref() && fetch::has_files(&d, &m.artifact))
}

/// The model transcription uses now: the chosen one if it is downloaded, else the default.
pub fn active() -> &'static VoiceModel {
    let m = chosen();
    if is_downloaded(m) { m } else { default_model() }
}

/// The loader's view of `m`'s files in `voice`.
pub(crate) fn with_files<R>(m: &VoiceModel, voice: &Path, f: impl FnOnce(&ModelFiles) -> R) -> R {
    let p = m.paths(voice);
    match m.arch {
        Arch::Transducer => f(&ModelFiles::Transducer(TransducerFiles { encoder: &p[0], decoder: &p[1], joiner: &p[2], tokens: &p[3] })),
        Arch::Moonshine => f(&ModelFiles::Moonshine(MoonshineFiles { encoder: &p[0], merged_decoder: &p[1], tokens: &p[2] })),
    }
}

/// Download `m` (and the engine's runtime, if missing) into the download folder, verifying each archive's
/// SHA-256 before unpacking. `progress(done, total)` reports bytes; setting `cancel` stops it (the partial file
/// is kept, so the next try resumes) and returns an error that is a [`fetch::Cancelled`].
pub fn download(m: &VoiceModel, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<PathBuf> {
    let dir = local::download_folder().ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?;
    download_into(m, &dir, progress, cancel)?;
    Ok(dir)
}

/// [`download`] into a given voice folder.
pub fn download_into(m: &VoiceModel, dir: &Path, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<()> {
    let runtime = local::runtime_folder().is_none().then_some(&local::RUNTIME);
    let arts: Vec<&Artifact> = runtime.into_iter().chain([&m.artifact]).collect();
    fetch::install_cancellable(dir, &arts, progress, cancel)
}

/// Delete `m` from the download folder (and any partial download of it). Models that came with the installer
/// stay. Returns whether anything was removed.
pub fn delete(m: &VoiceModel) -> Result<bool> {
    let dir = local::download_folder().ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?;
    delete_from(m, &dir)
}

/// [`delete`] from a given voice folder.
pub fn delete_from(m: &VoiceModel, dir: &Path) -> Result<bool> {
    if m.dir.is_empty() || m.dir.contains(['/', '\\']) || m.dir.contains("..") {
        bail!("bad model folder");
    }
    local::forget(dir.join(m.dir).as_path());
    let mut removed = false;
    let folder = dir.join(m.dir);
    if folder.is_dir() {
        fs::remove_dir_all(&folder)?;
        removed = true;
    }
    let part = fetch::partial(dir, &m.artifact);
    if part.is_file() {
        fs::remove_file(&part)?;
        removed = true;
    }
    Ok(removed)
}

/// Bytes of a partial download of `m` waiting to be resumed.
pub fn partial_bytes(m: &VoiceModel) -> u64 {
    local::download_folder().map_or(0, |d| fs::metadata(fetch::partial(&d, &m.artifact)).map_or(0, |x| x.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_catalog_is_pinned_to_official_releases() {
        let mut ids = std::collections::HashSet::new();
        for m in &CATALOG {
            assert!(ids.insert(m.id), "duplicate id {}", m.id);
            let a = &m.artifact;
            assert!(a.url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/"), "{}", m.id);
            assert!(a.url.ends_with(&format!("/{}.tar.bz2", m.dir)), "{}: the archive is named after its folder", m.id);
            assert_eq!(a.sha256.len(), 64);
            assert!(a.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
            assert!(a.bytes > 10_000_000 && a.bytes < 600_000_000, "{}: {} bytes", m.id, a.bytes);
            let want = match m.arch {
                Arch::Transducer => 4,
                Arch::Moonshine => 3,
            };
            assert_eq!(a.keep.len(), want, "{}", m.id);
            for (src, dst) in a.keep {
                assert_eq!(src, dst);
                assert!(dst.starts_with(&format!("{}/", m.dir)), "{dst} is inside {}", m.dir);
            }
            assert!(a.keep.last().unwrap().1.ends_with("/tokens.txt"));
            assert!(!m.languages.is_empty() && m.languages.iter().all(|l| l.len() == 2));
        }
        assert_eq!(default_model().id, DEFAULT);
        assert_eq!(default_model().artifact.sha256, local::MODEL.sha256, "the default is what first use downloads");
        assert!(CATALOG.iter().filter(|m| m.languages.len() > 4).count() == 1, "one wider multilingual option");
        assert!(CATALOG.iter().filter(|m| m.languages == ["en"]).count() == 1, "one tiny English model");
    }

    #[test]
    fn the_setting_picks_a_model_or_the_default() {
        assert_eq!(chosen_from(None).id, DEFAULT);
        assert_eq!(chosen_from(Some("moonshine-tiny")).id, "moonshine-tiny");
        assert_eq!(chosen_from(Some(" Parakeet-V3 ")).id, "parakeet-v3");
        assert_eq!(chosen_from(Some("whisper-cloud")).id, DEFAULT);
        assert!(by_id("").is_none());
    }

    #[test]
    fn a_download_is_verified_against_its_pinned_hash() {
        let dir = std::env::temp_dir().join(format!("foxy-models-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let m = &CATALOG[2];
        let f = dir.join("x.part");
        // Right size, wrong bytes: rejected without trusting the size alone.
        let mut out = fs::File::create(&f).unwrap();
        out.write_all(&vec![0u8; m.artifact.bytes as usize]).unwrap();
        drop(out);
        assert!(fetch::verify(&f, &m.artifact).is_err());
        // Wrong size: rejected.
        fs::write(&f, b"short").unwrap();
        assert!(fetch::verify(&f, &m.artifact).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_the_model_and_its_partial_download_only() {
        let dir = std::env::temp_dir().join(format!("foxy-models-del-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let m = &CATALOG[2];
        for (_, dst) in m.artifact.keep {
            let p = dir.join(dst);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"x").unwrap();
        }
        let other = dir.join(CATALOG[0].dir).join("tokens.txt");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, b"keep me").unwrap();
        let part = fetch::partial(&dir, &m.artifact);
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        fs::write(&part, b"half").unwrap();
        assert!(fetch::has_files(&dir, &m.artifact));
        assert!(delete_from(m, &dir).unwrap());
        assert!(!fetch::has_files(&dir, &m.artifact) && !part.exists());
        assert!(other.exists(), "other models stay");
        assert!(!delete_from(m, &dir).unwrap(), "nothing left to delete");
        let _ = fs::remove_dir_all(&dir);
    }
}
