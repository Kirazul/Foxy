//! Settings live in the user's environment (`HKCU\Environment`), like `setx` would store them, so the CLI, the MCP
//! server and new shells all see the same values. Reading order for a name: what the Settings window saved in
//! this process, then the process environment, then the saved environment (so a key saved with `setx` works
//! even in shells started before it was set).
//!
//! The API key is a secret: it is only ever written to `HKCU\Environment` and never logged.

use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::{Result, bail};
use foxy_core::{DEFAULT_BASE_URL, DEFAULT_MODEL, DEFAULT_STT_MODEL, ModelConfig};
use foxy_face::{FoxSize, Settings};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, LPARAM, WPARAM};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::HSTRING;

/// A value to store (`Some`) or remove (`None`).
pub type Change = (&'static str, Option<String>);

/// Values saved by the Settings window during this run (`None` = removed). They win over the process environment,
/// which was inherited at startup and is stale after a save.
static OVERRIDES: Mutex<BTreeMap<&'static str, Option<String>>> = Mutex::new(BTreeMap::new());

/// Settings read with `std::env::var` by other crates (guard, brain, face). They are also set in this process's
/// environment on save so they apply at once.
const PROCESS_ENV: &[&str] =
    &["FOXY_REASONING", "FOXY_FULL_ACCESS", "FOXY_SHARED_CURSOR", "FOXY_THEME", "FOXY_FOX_SIZE", "FOXY_HOTKEY"];

/// Read a value from `HKCU\<subkey>`.
fn read_reg(subkey: &str, name: &str) -> Option<String> {
    let mut buf = vec![0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: buf is valid for `size` bytes; the strings are valid UTF-16 for the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]))
}

/// Read a value from HKCU\Environment.
fn saved_env(name: &str) -> Option<String> {
    read_reg("Environment", name)
}

/// Store (or with `None`, delete) a value in HKCU\Environment.
fn write_saved_env(name: &str, value: Option<&str>) -> Result<()> {
    let (key, val) = (HSTRING::from("Environment"), HSTRING::from(name));
    let status = match value {
        Some(v) => {
            let data: Vec<u16> = v.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: data is a null-terminated UTF-16 buffer of the size passed, valid for the call.
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &val, REG_SZ.0, Some(data.as_ptr().cast()), (data.len() * 2) as u32) }
        }
        // SAFETY: plain strings valid for the call.
        None => match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &val) } {
            e if e == ERROR_FILE_NOT_FOUND => return Ok(()),
            e => e,
        },
    };
    if status.is_err() {
        bail!("couldn't save {name} ({})", status.to_hresult().message());
    }
    Ok(())
}

/// Precedence for one name: saved this run, then the process environment, then the saved environment.
/// Empty values count as missing.
fn resolve(over: Option<Option<String>>, env: impl FnOnce() -> Option<String>, saved: impl FnOnce() -> Option<String>) -> Option<String> {
    let present = |v: Option<String>| v.filter(|v| !v.trim().is_empty());
    match over {
        Some(v) => present(v),
        None => present(env()).or_else(|| present(saved())),
    }
}

/// The current value of a setting.
pub fn get(name: &str) -> Option<String> {
    let over = OVERRIDES.lock().ok().and_then(|o| o.get(name).cloned());
    resolve(over, || std::env::var(name).ok(), || saved_env(name))
}

/// The model configuration, or None when no key is set anywhere.
pub fn model() -> Option<ModelConfig> {
    ModelConfig::from_lookup(get)
}

/// Shown by the command-line roles when no key is set.
pub const NO_KEY: &str = "No model key found. Start Foxy and open Settings (tray icon → Settings…), or:\n\n\
    setx FOXY_API_KEY \"your-key\"\n\n\
    (with FOXY_BASE_URL for any OpenAI-compatible endpoint or https://api.anthropic.com/v1; GROQ_API_KEY alone \
    uses Groq)";

/// The model configuration as it would be after `changes` (for testing typed values before saving).
pub fn model_with(changes: &[Change]) -> Option<ModelConfig> {
    ModelConfig::from_lookup(|k| lookup_with(changes, k, get))
}

fn lookup_with(changes: &[Change], name: &str, base: impl Fn(&str) -> Option<String>) -> Option<String> {
    match changes.iter().find(|(n, _)| *n == name) {
        Some((_, v)) => v.clone().filter(|v| !v.trim().is_empty()),
        None => base(name),
    }
}

fn truthy(v: Option<String>) -> bool {
    v.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// What the Settings window shows, from a lookup. Keys are only reported as present, never copied.
pub fn settings_from(lookup: impl Fn(&str) -> Option<String>, fox_size: FoxSize, hotkey: String) -> Settings {
    let get = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
    let theme = get("FOXY_THEME").map(|t| t.trim().to_ascii_lowercase()).filter(|t| t == "dark" || t == "light");
    let base_url: String = get("FOXY_BASE_URL").unwrap_or_else(|| DEFAULT_BASE_URL.into()).trim_end_matches('/').into();
    // As ModelConfig reads it: a voice key without an endpoint means the chat endpoint; nothing at all is local.
    let stt_base_url = match get("FOXY_STT_BASE_URL") {
        Some(u) => u.trim().trim_end_matches('/').to_string(),
        None if get("FOXY_STT_API_KEY").is_some() => base_url.clone(),
        None => foxy_core::LOCAL_STT.into(),
    };
    Settings {
        base_url,
        model: get("FOXY_MODEL").unwrap_or_else(|| DEFAULT_MODEL.into()),
        has_key: ["FOXY_API_KEY", "GROQ_API_KEY", "OPENAI_API_KEY"].iter().any(|k| get(k).is_some()),
        new_key: None,
        effort: get("FOXY_REASONING").map(|e| e.trim().to_ascii_lowercase()).unwrap_or_default(),
        stt_base_url,
        stt_model: get("FOXY_STT_MODEL").unwrap_or_else(|| DEFAULT_STT_MODEL.into()),
        stt_has_key: get("FOXY_STT_API_KEY").is_some(),
        stt_new_key: None,
        fox_size,
        theme: theme.unwrap_or_else(|| "system".into()),
        full_access: truthy(get("FOXY_FULL_ACCESS")),
        shared_cursor: foxy_core::ghost::enabled_from(get("FOXY_SHARED_CURSOR").as_deref()),
        hotkey,
    }
}

/// The settings now (`hotkey` is the one registered, from `Face::hotkey`).
pub fn current(hotkey: String) -> Settings {
    settings_from(get, foxy_face::fox_size(), hotkey)
}

/// What to store for `s`. A key is only written when one was typed; choosing "same as chat" for voice removes the
/// voice endpoint and key.
pub fn changes(s: &Settings) -> Vec<Change> {
    let opt = |v: &str| Some(v.trim().to_string()).filter(|v| !v.is_empty());
    let url = |v: &str| opt(v.trim().trim_end_matches('/'));
    let mut out: Vec<Change> = vec![
        ("FOXY_BASE_URL", url(&s.base_url)),
        ("FOXY_MODEL", opt(&s.model)),
        ("FOXY_REASONING", opt(&s.effort.to_ascii_lowercase())),
        ("FOXY_STT_BASE_URL", url(&s.stt_base_url)),
        ("FOXY_STT_MODEL", opt(&s.stt_model)),
        ("FOXY_FOX_SIZE", Some(s.fox_size.label().to_string())),
        ("FOXY_THEME", opt(&s.theme).filter(|t| t != "system")),
        ("FOXY_FULL_ACCESS", s.full_access.then(|| "1".to_string())),
        // On is the default: only "off" is stored.
        ("FOXY_SHARED_CURSOR", (!s.shared_cursor).then(|| "0".to_string())),
        ("FOXY_HOTKEY", opt(&s.hotkey)),
    ];
    if let Some(k) = s.new_key.as_deref().and_then(opt) {
        out.push(("FOXY_API_KEY", Some(k)));
    }
    if s.stt_base_url.trim().is_empty() {
        out.push(("FOXY_STT_API_KEY", None));
    } else if let Some(k) = s.stt_new_key.as_deref().and_then(opt) {
        out.push(("FOXY_STT_API_KEY", Some(k)));
    }
    out
}

/// Store `changes` in HKCU\Environment, apply them to this process, and tell other apps (new shells) about it.
pub fn save(changes: &[Change]) -> Result<()> {
    let mut first_err = None;
    for (name, value) in changes {
        if let Err(e) = write_saved_env(name, value.as_deref()) {
            first_err.get_or_insert(e);
            continue;
        }
        if let Ok(mut o) = OVERRIDES.lock() {
            o.insert(name, value.clone());
        }
        if PROCESS_ENV.contains(name) {
            // SAFETY: Rust documents `set_var`/`remove_var` as always safe to call on Windows, in single- and
            // multi-threaded programs (the OS serialises access to the process environment block).
            unsafe {
                match value {
                    Some(v) => std::env::set_var(name, v),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
    // Broadcasting waits for every top-level window (up to 1 s for a slow one): do it off this thread.
    std::thread::spawn(broadcast_environment_change);
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// WM_SETTINGCHANGE "Environment", so Explorer gives new shells the saved values.
fn broadcast_environment_change() {
    let what: Vec<u16> = "Environment".encode_utf16().chain(std::iter::once(0)).collect();
    let mut result = 0usize;
    // SAFETY: what is a null-terminated string that outlives the call; result is a valid out-pointer.
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(what.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1000,
            Some(&mut result),
        );
    }
}

/// The user's name from the welcome window (`HKCU\Software\Foxy\UserName`), if they gave one.
pub fn user_name() -> Option<String> {
    read_reg(r"Software\Foxy", "UserName").map(|n| n.trim().to_string()).filter(|n| !n.is_empty())
}

/// Settings read from the environment by the crates. Copied from the user's saved environment when the process
/// didn't inherit them (e.g. a shell started before `setx`).
const SETTINGS: &[&str] = &[
    "FOXY_FULL_ACCESS",
    "FOXY_SHARED_CURSOR",
    "FOXY_READ_ONLY",
    "FOXY_SHOW_IN_CAPTURE",
    "FOXY_THEME",
    "FOXY_HOTKEY",
    "FOXY_FOX_SIZE",
    "FOXY_REASONING",
    "FOXY_LANGUAGE",
];

/// Call once at startup, before any thread is spawned.
pub fn import_saved_settings() {
    for name in SETTINGS {
        if std::env::var_os(name).is_none()
            && let Some(v) = saved_env(name)
        {
            // SAFETY: called at the start of main, before any other thread exists.
            unsafe { std::env::set_var(name, v) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn override_beats_process_env_beats_saved() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(resolve(Some(some("over")), || some("env"), || some("saved")), some("over"));
        assert_eq!(resolve(Some(None), || some("env"), || some("saved")), None, "removed in Settings");
        assert_eq!(resolve(None, || some("env"), || some("saved")), some("env"));
        assert_eq!(resolve(None, || some("  "), || some("saved")), some("saved"), "empty counts as missing");
        assert_eq!(resolve(None, || None, || None), None);
    }

    #[test]
    fn settings_never_carry_a_key() {
        let s = settings_from(env(&[("GROQ_API_KEY", "gsk-secret"), ("FOXY_STT_API_KEY", "sk-x")]), FoxSize::Large, "Ctrl+Alt+F".into());
        assert!(s.has_key && s.stt_has_key);
        assert_eq!((&s.new_key, &s.stt_new_key), (&None, &None));
        assert!(!format!("{s:?}").contains("secret"));
        assert_eq!(s.base_url, DEFAULT_BASE_URL);
        assert_eq!(s.model, DEFAULT_MODEL);
        assert_eq!(s.stt_model, DEFAULT_STT_MODEL);
        assert_eq!(s.stt_base_url, DEFAULT_BASE_URL, "a voice key alone means the chat endpoint, as ModelConfig reads it");
        assert_eq!(settings_from(env(&[]), FoxSize::Medium, String::new()).stt_base_url, "local");
        assert_eq!(s.theme, "system");
        assert!(!s.full_access);
        assert!(s.shared_cursor, "the shared cursor is on by default");
        assert!(!settings_from(env(&[]), FoxSize::Medium, String::new()).has_key);
    }

    #[test]
    fn settings_round_trip_through_changes() {
        let saved = env(&[
            ("FOXY_API_KEY", "sk-old"),
            ("FOXY_BASE_URL", "https://api.anthropic.com/v1/"),
            ("FOXY_MODEL", "claude-haiku-5-5"),
            ("FOXY_REASONING", "High"),
            ("FOXY_THEME", "dark"),
            ("FOXY_FULL_ACCESS", "yes"),
            ("FOXY_SHARED_CURSOR", "off"),
            ("FOXY_STT_BASE_URL", "https://api.groq.com/openai/v1"),
            ("FOXY_STT_MODEL", "whisper-large-v3-turbo"),
        ]);
        let s = settings_from(&saved, FoxSize::Small, "Win+Shift+F".into());
        assert_eq!(s.base_url, "https://api.anthropic.com/v1");
        assert_eq!(s.effort, "high");
        assert!(s.full_access);
        let ch = changes(&s);
        let get = |k: &str| ch.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(get("FOXY_API_KEY"), None, "no key typed: the saved key is left alone");
        assert_eq!(get("FOXY_STT_API_KEY"), None, "voice key untouched when none typed");
        assert_eq!(get("FOXY_BASE_URL"), Some(Some("https://api.anthropic.com/v1".into())));
        assert_eq!(get("FOXY_REASONING"), Some(Some("high".into())));
        assert_eq!(get("FOXY_THEME"), Some(Some("dark".into())));
        assert_eq!(get("FOXY_FULL_ACCESS"), Some(Some("1".into())));
        assert!(!s.shared_cursor);
        assert_eq!(get("FOXY_SHARED_CURSOR"), Some(Some("0".into())));
        assert_eq!(get("FOXY_FOX_SIZE"), Some(Some("small".into())));
        assert_eq!(get("FOXY_HOTKEY"), Some(Some("Win+Shift+F".into())));
        // Applying the changes over the saved values gives the same Settings back.
        let after = settings_from(|k| lookup_with(&ch, k, &saved), FoxSize::Small, "Win+Shift+F".into());
        assert_eq!(after, s);
    }

    #[test]
    fn changes_write_typed_keys_and_clear_voice_when_same_as_chat() {
        let s = Settings {
            new_key: Some("  sk-new ".into()),
            stt_base_url: String::new(),
            stt_new_key: Some("ignored".into()),
            theme: "system".into(),
            full_access: false,
            shared_cursor: true,
            ..Default::default()
        };
        let ch = changes(&s);
        assert!(ch.contains(&("FOXY_SHARED_CURSOR", None)), "on is the default, nothing stored");
        assert!(ch.contains(&("FOXY_API_KEY", Some("sk-new".into()))));
        assert!(ch.contains(&("FOXY_STT_API_KEY", None)));
        assert!(ch.contains(&("FOXY_STT_BASE_URL", None)));
        assert!(ch.contains(&("FOXY_THEME", None)));
        assert!(ch.contains(&("FOXY_FULL_ACCESS", None)));
        let voice = Settings { stt_base_url: "https://api.openai.com/v1".into(), stt_new_key: Some("sk-v".into()), ..s };
        assert!(changes(&voice).contains(&("FOXY_STT_API_KEY", Some("sk-v".into()))));
    }

    #[test]
    fn typed_values_layer_over_saved_ones_for_probes() {
        let saved = env(&[("GROQ_API_KEY", "gsk-1")]);
        let ch: Vec<Change> = vec![("FOXY_BASE_URL", Some("https://api.openai.com/v1".into())), ("FOXY_API_KEY", Some("sk-2".into()))];
        let cfg = ModelConfig::from_lookup(|k| lookup_with(&ch, k, &saved)).unwrap();
        assert_eq!(cfg.base_url, "https://api.openai.com/v1");
        assert_eq!(cfg.api_key, "sk-2");
        assert!(cfg.stt_is_local(), "voice is offline unless a voice endpoint or key is set");
    }

    #[test]
    fn local_voice_round_trips_and_keeps_a_saved_cloud_key() {
        let saved = env(&[("FOXY_API_KEY", "sk-1"), ("FOXY_STT_API_KEY", "gsk-voice")]);
        let s = Settings { stt_base_url: foxy_core::LOCAL_STT.into(), ..settings_from(&saved, FoxSize::Medium, String::new()) };
        let ch = changes(&s);
        assert!(ch.contains(&("FOXY_STT_BASE_URL", Some("local".into()))));
        assert!(!ch.iter().any(|(n, _)| *n == "FOXY_STT_API_KEY"), "switching to local leaves the cloud voice key for later");
        let cfg = ModelConfig::from_lookup(|k| lookup_with(&ch, k, &saved)).unwrap();
        assert!(cfg.stt_is_local());
    }
}
