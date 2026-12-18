//! API keys in Windows Credential Manager (generic credentials "Foxy/<provider>", this user only), instead of
//! plain text in `HKCU\Environment` where every program the user runs can read them. Foxy reads them into its own
//! process only (see `config::get`); they are never written to any environment.
//!
//! Keys saved by older versions (FOXY_API_KEY, FOXY_KEY_<PROVIDER> in `HKCU\Environment`) move here on first
//! run: the environment copy is removed only once the credential is written and reads back the same.

use anyhow::{Result, bail};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{HSTRING, PWSTR};

/// The active key's name; the others are `FOXY_KEY_<PROVIDER>`.
pub const ACTIVE: &str = "FOXY_API_KEY";

/// Settings names that hold one of Foxy's own keys. Shared keys (GROQ_API_KEY, OPENAI_API_KEY) belong to other
/// apps too and stay where the user put them.
pub fn is_secret(name: &str) -> bool {
    name == ACTIVE || (name.starts_with("FOXY_KEY_") && name.len() > "FOXY_KEY_".len())
}

/// The credential that keeps setting `name`: "Foxy/active" for the active key, "Foxy/<provider>" for the others.
pub fn target(name: &str) -> String {
    match name.strip_prefix("FOXY_KEY_") {
        Some(p) => format!("Foxy/{}", p.to_ascii_lowercase()),
        None => "Foxy/active".into(),
    }
}

/// The secret stored under `target`, if any.
pub fn read(target: &str) -> Option<String> {
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: valid string and out-pointer; the buffer is freed with CredFree below.
    unsafe { CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut cred) }.ok()?;
    // SAFETY: CredReadW succeeded, so `cred` points to a credential whose blob has CredentialBlobSize bytes.
    let value = unsafe {
        let c = &*cred;
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
        let s = String::from_utf16(&units).ok();
        CredFree(cred as *const _);
        s
    };
    value.filter(|v| !v.trim().is_empty())
}

/// Store `secret` under `target` (this Windows user only; it follows the user to other PCs only if the user's
/// profile roams).
pub fn write(target: &str, secret: &str) -> Result<()> {
    let mut name: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let mut user: Vec<u16> = "Foxy".encode_utf16().chain(std::iter::once(0)).collect();
    let mut blob: Vec<u8> = secret.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: every pointer in `cred` is valid for the call; Windows copies what it keeps.
    let r = unsafe { CredWriteW(&cred, 0) };
    blob.iter_mut().for_each(|b| *b = 0);
    if let Err(e) = r {
        bail!("couldn't store the key in Windows Credential Manager ({})", e.message());
    }
    Ok(())
}

/// Remove the credential under `target` (nothing to do when there is none).
pub fn delete(target: &str) -> Result<()> {
    // SAFETY: valid string for the call.
    match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, None) } {
        Err(e) if e.code() != ERROR_NOT_FOUND.to_hresult() => bail!("couldn't remove the key from Windows Credential Manager ({})", e.message()),
        _ => Ok(()),
    }
}

/// Where keys are kept, for [`migrate`] (the real stores, or fakes in tests).
pub trait Stores {
    fn env(&self, name: &str) -> Option<String>;
    fn remove_env(&mut self, name: &str) -> Result<()>;
    fn cred(&self, target: &str) -> Option<String>;
    fn put_cred(&mut self, target: &str, secret: &str) -> Result<()>;
}

/// Move each key in `names` from the saved environment to Credential Manager. A key moves only when its
/// credential reads back exactly; otherwise the environment copy stays (nothing is lost). Returns the names moved.
pub fn migrate(names: &[&'static str], s: &mut impl Stores) -> Vec<&'static str> {
    let mut moved = Vec::new();
    for &name in names.iter().filter(|n| is_secret(n)) {
        let Some(key) = s.env(name).filter(|k| !k.trim().is_empty()) else { continue };
        let target = target(name);
        // A credential written by a newer save wins: only fill an empty slot, then drop the old copy if it
        // matches what is stored.
        if s.cred(&target).is_none() && s.put_cred(&target, &key).is_err() {
            continue;
        }
        if s.cred(&target).as_deref() == Some(key.as_str()) && s.remove_env(name).is_ok() {
            moved.push(name);
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Fake {
        env: BTreeMap<String, String>,
        creds: BTreeMap<String, String>,
        /// Writes "succeed" but store something else (a broken store): nothing may be removed then.
        corrupt: bool,
        fail_write: bool,
    }

    impl Stores for Fake {
        fn env(&self, name: &str) -> Option<String> {
            self.env.get(name).cloned()
        }
        fn remove_env(&mut self, name: &str) -> Result<()> {
            self.env.remove(name);
            Ok(())
        }
        fn cred(&self, target: &str) -> Option<String> {
            self.creds.get(target).cloned()
        }
        fn put_cred(&mut self, target: &str, secret: &str) -> Result<()> {
            if self.fail_write {
                bail!("no");
            }
            let v = if self.corrupt { "garbled".to_string() } else { secret.to_string() };
            self.creds.insert(target.into(), v);
            Ok(())
        }
    }

    const NAMES: &[&str] = &["FOXY_API_KEY", "FOXY_KEY_ANTHROPIC", "FOXY_KEY_OPENROUTER", "GROQ_API_KEY"];

    fn fake(pairs: &[(&str, &str)]) -> Fake {
        Fake { env: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Default::default() }
    }

    #[test]
    fn names_and_targets() {
        assert!(is_secret("FOXY_API_KEY") && is_secret("FOXY_KEY_ANTHROPIC"));
        assert!(!is_secret("GROQ_API_KEY") && !is_secret("OPENAI_API_KEY") && !is_secret("FOXY_KEY_") && !is_secret("FOXY_MODEL"));
        assert_eq!(target("FOXY_KEY_ANTHROPIC"), "Foxy/anthropic");
        assert_eq!(target("FOXY_API_KEY"), "Foxy/active");
    }

    #[test]
    fn keys_move_and_the_old_copy_goes_only_after_a_read_back() {
        let mut s = fake(&[("FOXY_API_KEY", "fake-key-1"), ("FOXY_KEY_ANTHROPIC", "fake-key-1"), ("GROQ_API_KEY", "fake-shared")]);
        let moved = migrate(NAMES, &mut s);
        assert_eq!(moved, vec!["FOXY_API_KEY", "FOXY_KEY_ANTHROPIC"]);
        assert_eq!(s.cred("Foxy/active").as_deref(), Some("fake-key-1"));
        assert_eq!(s.cred("Foxy/anthropic").as_deref(), Some("fake-key-1"));
        assert!(s.env("FOXY_API_KEY").is_none() && s.env("FOXY_KEY_ANTHROPIC").is_none());
        assert_eq!(s.env("GROQ_API_KEY").as_deref(), Some("fake-shared"), "shared keys are never touched");
        // Running again changes nothing.
        assert!(migrate(NAMES, &mut s).is_empty());
    }

    #[test]
    fn nothing_is_lost_when_the_store_misbehaves() {
        let mut broken = Fake { corrupt: true, ..fake(&[("FOXY_API_KEY", "fake-key-2")]) };
        assert!(migrate(NAMES, &mut broken).is_empty());
        assert_eq!(broken.env("FOXY_API_KEY").as_deref(), Some("fake-key-2"), "kept: the credential didn't read back");
        let mut failing = Fake { fail_write: true, ..fake(&[("FOXY_API_KEY", "fake-key-3")]) };
        assert!(migrate(NAMES, &mut failing).is_empty());
        assert_eq!(failing.env("FOXY_API_KEY").as_deref(), Some("fake-key-3"));
    }

    #[test]
    fn a_newer_credential_is_never_overwritten_by_an_old_copy() {
        let mut s = fake(&[("FOXY_API_KEY", "fake-old")]);
        s.creds.insert("Foxy/active".into(), "fake-new".into());
        assert!(migrate(NAMES, &mut s).is_empty());
        assert_eq!(s.cred("Foxy/active").as_deref(), Some("fake-new"));
        assert_eq!(s.env("FOXY_API_KEY").as_deref(), Some("fake-old"), "different: left for the user to sort out");
    }

    /// The real Credential Manager, with a throwaway target and a fake key (never a real one).
    #[test]
    fn credential_manager_round_trip() {
        let target = format!("Foxy-test/{}-{}", std::process::id(), std::thread::current().name().unwrap_or("t").len());
        let fake = "fake-key-ÿ-not-a-secret";
        write(&target, fake).unwrap();
        assert_eq!(read(&target).as_deref(), Some(fake));
        write(&target, "fake-key-2").unwrap();
        assert_eq!(read(&target).as_deref(), Some("fake-key-2"), "a second write replaces it");
        delete(&target).unwrap();
        assert_eq!(read(&target), None);
        delete(&target).unwrap();
    }
}
