//! One-time download of the offline voice engine (portable copies; the installer ships it): pinned URLs,
//! resumable, SHA-256 verified before anything is unpacked, and files only appear once complete.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// A pinned archive and the files Foxy keeps from it.
pub struct Artifact {
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
    /// (path inside the archive, destination under the voice folder).
    pub keep: &'static [(&'static str, &'static str)],
}

impl Artifact {
    fn file_name(&self) -> &'static str {
        self.url.rsplit('/').next().unwrap_or("download")
    }
}

/// Unpacked archives are kept here until their files are moved into place; partial downloads stay for resuming.
const WORK_DIR: &str = ".download";
/// No byte for this long means the connection is dead.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// True when every file `art` provides is in `dir`.
pub(crate) fn has_files(dir: &Path, art: &Artifact) -> bool {
    art.keep.iter().all(|(_, dest)| fs::metadata(dir.join(dest)).is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// Download and unpack whatever is missing from `dir`. `progress(done, total)` is called as bytes arrive.
pub(crate) fn install(dir: &Path, artifacts: &[&Artifact], progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    install_with(dir, artifacts, progress, &mut |a, p, f| download(a, p, f, None))
}

/// [`install`] that stops (keeping the partial download for next time) as soon as `cancel` is set.
pub(crate) fn install_cancellable(
    dir: &Path,
    artifacts: &[&Artifact],
    progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<()> {
    install_with(dir, artifacts, progress, &mut |a, p, f| download(a, p, f, Some(cancel)))
}

/// The error [`install_cancellable`] returns when it was cancelled.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("download cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Where partial downloads of `art` wait under `dir` (deleted with the model).
pub(crate) fn partial(dir: &Path, art: &Artifact) -> PathBuf {
    dir.join(WORK_DIR).join(format!("{}.part", art.file_name()))
}

type Fetcher<'a> = dyn FnMut(&Artifact, &Path, &mut dyn FnMut(u64)) -> Result<()> + 'a;

/// [`install`] with the download step supplied (tests use a local copy).
fn install_with(dir: &Path, artifacts: &[&Artifact], progress: &mut dyn FnMut(u64, u64), fetch: &mut Fetcher) -> Result<()> {
    let missing: Vec<&Artifact> = artifacts.iter().copied().filter(|a| !has_files(dir, a)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let work = dir.join(WORK_DIR);
    fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let total: u64 = missing.iter().map(|a| a.bytes).sum();
    let mut before = 0u64;
    for art in missing {
        let part = work.join(format!("{}.part", art.file_name()));
        let already = verify(&part, art).is_ok();
        if !already {
            fetch(art, &part, &mut |done| progress(before + done, total))?;
            if let Err(e) = verify(&part, art) {
                let _ = fs::remove_file(&part);
                return Err(e);
            }
        }
        before += art.bytes;
        progress(before, total);
        unpack(&part, art, dir, &work)?;
        let _ = fs::remove_file(&part);
    }
    let _ = fs::remove_dir(&work); // only if empty
    Ok(())
}

/// The file is exactly the pinned size and hash.
pub(crate) fn verify(path: &Path, art: &Artifact) -> Result<()> {
    let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len != art.bytes {
        bail!("{} is {len} bytes, expected {}", art.file_name(), art.bytes);
    }
    let hash = sha256_file(path)?;
    if !hash.eq_ignore_ascii_case(art.sha256) {
        bail!("{} failed its SHA-256 check (got {hash}); the download was corrupted or tampered with", art.file_name());
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// What to do with a partial file, given the server's answer to `Range: bytes=<have>-`.
#[derive(Debug, PartialEq, Eq)]
enum Resume {
    /// 206: append to the `have` bytes already on disk.
    Append,
    /// 200: the server ignored the range; start over.
    Restart,
    /// 416: nothing left to send (the file is already complete, or longer than expected: verify decides).
    Done,
}

fn resume(status: u16, have: u64) -> Result<Resume> {
    match status {
        206 if have > 0 => Ok(Resume::Append),
        200 | 206 => Ok(Resume::Restart),
        416 if have > 0 => Ok(Resume::Done),
        s => bail!("download failed: HTTP {s}"),
    }
}

fn agent() -> Agent {
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(READ_TIMEOUT))
        .http_status_as_error(false)
        .user_agent(foxy_core::USER_AGENT)
        .build()
        .into()
}

/// Download `art` into `part`, resuming from what is already there.
fn download(art: &Artifact, part: &Path, progress: &mut dyn FnMut(u64), cancel: Option<&AtomicBool>) -> Result<()> {
    let mut have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if have > art.bytes {
        fs::remove_file(part)?;
        have = 0;
    }
    let mut req = agent().get(art.url);
    if have > 0 {
        req = req.header("Range", &format!("bytes={have}-"));
    }
    let resp = req.call().map_err(|e| anyhow!("downloading {}: {e}", art.file_name()))?;
    let mode = resume(resp.status().as_u16(), have)?;
    if mode == Resume::Done {
        return Ok(());
    }
    let mut out = match mode {
        Resume::Append => OpenOptions::new().append(true).open(part)?,
        _ => {
            have = 0;
            File::create(part)?
        }
    };
    let mut body = resp.into_body().into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(anyhow!("downloading {}: {e} (run it again to resume)", art.file_name())),
        };
        out.write_all(&buf[..n])?;
        have += n as u64;
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            out.flush()?;
            return Err(Cancelled.into());
        }
        if have > art.bytes {
            bail!("{} is larger than expected", art.file_name());
        }
        progress(have);
    }
    out.flush()?;
    Ok(())
}

/// Windows' own tar (bsdtar, in every Windows 10 1803+): unpacks .tar.bz2 without adding a decompressor to Foxy.
fn tar_exe() -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join(r"System32\tar.exe")
}

/// Unpack the kept files of a verified archive into a fresh scratch folder, then move them into `dir`.
fn unpack(archive: &Path, art: &Artifact, dir: &Path, work: &Path) -> Result<()> {
    let scratch = work.join(format!("{}.unpacked", art.file_name()));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch)?;
    let out = Command::new(tar_exe())
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&scratch)
        .args(art.keep.iter().map(|(inner, _)| *inner))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("running tar.exe to unpack the voice engine")?;
    if !out.status.success() {
        let _ = fs::remove_dir_all(&scratch);
        bail!("unpacking {} failed: {}", art.file_name(), String::from_utf8_lossy(&out.stderr).trim());
    }
    for (inner, dest) in art.keep {
        let (from, to) = (scratch.join(inner), dir.join(dest));
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(&to);
        fs::rename(&from, &to).with_context(|| format!("{} has no {inner}", art.file_name()))?;
    }
    let _ = fs::remove_dir_all(&scratch);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("foxy-voice-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sha_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// An artifact whose `sha256` and `bytes` describe `data` (leaked: tests only).
    fn artifact_for(data: &[u8], keep: &'static [(&'static str, &'static str)]) -> &'static Artifact {
        let sha: &'static str = Box::leak(sha_hex(data).into_boxed_str());
        Box::leak(Box::new(Artifact { url: "https://example.invalid/x/pack.tar", sha256: sha, bytes: data.len() as u64, keep }))
    }

    #[test]
    fn verify_checks_size_and_hash() {
        let d = temp_dir("verify");
        let f = d.join("a.part");
        fs::write(&f, b"hello voice").unwrap();
        let good = artifact_for(b"hello voice", &[]);
        assert!(verify(&f, good).is_ok());
        let tampered = Artifact { sha256: "00".repeat(32).leak(), ..*good };
        assert!(verify(&f, &tampered).unwrap_err().to_string().contains("SHA-256"));
        let short = Artifact { bytes: 3, ..*good };
        assert!(verify(&f, &short).unwrap_err().to_string().contains("expected 3"));
        assert!(verify(&d.join("missing"), good).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn resume_follows_the_server() {
        assert_eq!(resume(206, 100).unwrap(), Resume::Append);
        assert_eq!(resume(200, 100).unwrap(), Resume::Restart, "range ignored: start over");
        assert_eq!(resume(200, 0).unwrap(), Resume::Restart);
        assert_eq!(resume(416, 100).unwrap(), Resume::Done);
        assert!(resume(416, 0).is_err());
        assert!(resume(404, 0).is_err());
        assert!(resume(503, 10).is_err());
    }

    /// The whole pipeline except HTTP: a real .tar.bz2 made with Windows' tar, verified, unpacked and placed.
    #[test]
    fn install_verifies_unpacks_and_places_files() {
        let d = temp_dir("install");
        let src = d.join("src");
        fs::create_dir_all(src.join("pack/lib")).unwrap();
        fs::write(src.join("pack/lib/engine.dll"), b"dll bytes").unwrap();
        fs::write(src.join("pack/lib/extra.txt"), b"not kept").unwrap();
        let archive = d.join("pack.tar.bz2");
        let ok = Command::new(tar_exe()).arg("-cjf").arg(&archive).arg("-C").arg(&src).arg("pack").status().unwrap();
        assert!(ok.success());
        let data = fs::read(&archive).unwrap();
        let art = artifact_for(&data, &[("pack/lib/engine.dll", "engine.dll")]);

        let voice = d.join("voice");
        let mut calls = 0;
        let mut fetch = |a: &Artifact, part: &Path, p: &mut dyn FnMut(u64)| {
            calls += 1;
            fs::write(part, &data).unwrap();
            p(a.bytes);
            Ok(())
        };
        let mut seen = Vec::new();
        install_with(&voice, &[art], &mut |done, total| seen.push((done, total)), &mut fetch).unwrap();
        assert_eq!(fs::read(voice.join("engine.dll")).unwrap(), b"dll bytes");
        assert!(!voice.join("extra.txt").exists() && !voice.join(WORK_DIR).exists(), "only kept files remain");
        assert_eq!(seen.last(), Some(&(art.bytes, art.bytes)));
        assert!(has_files(&voice, art));

        // Already installed: nothing is fetched again.
        install_with(&voice, &[art], &mut |_, _| {}, &mut fetch).unwrap();
        assert_eq!(calls, 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_corrupt_download_is_deleted_and_nothing_is_installed() {
        let d = temp_dir("corrupt");
        let art = artifact_for(b"the real bytes", &[("pack/a.dll", "a.dll")]);
        let mut fetch = |_: &Artifact, part: &Path, _: &mut dyn FnMut(u64)| {
            fs::write(part, b"evil bytes here").unwrap();
            Ok(())
        };
        let err = install_with(&d, &[art], &mut |_, _| {}, &mut fetch).unwrap_err();
        assert!(err.to_string().contains("expected"), "{err}");
        assert!(!d.join("a.dll").exists());
        assert!(!d.join(WORK_DIR).join("pack.tar.part").exists(), "bad partial file removed");
        let _ = fs::remove_dir_all(&d);
    }
}
