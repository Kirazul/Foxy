//! Settings live in the user's environment (`HKCU\Environment`), like `setx` would store them, so the CLI, the MCP
//! server and new shells all see the same values. Reading order for a name: what the Settings window saved in
//! this process, then the process environment, then the saved environment (so a key saved with `setx` works
//! even in shells started before it was set).
//!
//! The API key is a secret: it lives in Windows Credential Manager (see [`crate::secrets`]), is read into this
//! process only, and is never logged. Besides the active key (FOXY_API_KEY), each provider's key is kept as
//! `FOXY_KEY_<PROVIDER>`, so switching providers in Settings and back needs no new key. A key in the process
//! environment still wins (an override for scripts and tests).

use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::{Result, bail};
use foxy_core::providers::{self, PROVIDERS};
use foxy_core::{DEFAULT_BASE_URL, DEFAULT_MODEL, ModelConfig};
use foxy_face::{Face, FoxSize, Mode, Settings};

use crate::secrets;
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
const PROCESS_ENV: &[&str] = &[
    "FOXY_REASONING",
    "FOXY_FULL_ACCESS",
    "FOXY_SHARED_CURSOR",
    "FOXY_THEME",
    "FOXY_FOX_SIZE",
    "FOXY_HOTKEY",
    "FOXY_VOICE_HOTKEY",
    "FOXY_LANGUAGE",
    "FOXY_SOUNDS",
    "FOXY_SOUND_VOLUME",
    "FOXY_WAKE_PHRASE",
    "FOXY_WAKE_SENSITIVITY",
    "FOXY_SPEAK_REPLIES",
    "FOXY_VOICE_MODEL",
    "FOXY_MODE",
    "FOXY_KNOWLEDGE",
    "FOXY_KNOWLEDGE_DIR",
    "FOXY_WEB_LOOKUP",
    "FOXY_LEARN",
];

/// Cloud speech-to-text settings from older versions (voice is offline only now). Saving Settings removes them;
/// shared keys such as GROQ_API_KEY stay, since other apps may use them.
const STALE: &[&str] = &["FOXY_STT_BASE_URL", "FOXY_STT_API_KEY", "FOXY_STT_MODEL"];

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

/// The current value of a setting. Keys come from Credential Manager (or, until they move there, the saved
/// environment).
pub fn get(name: &str) -> Option<String> {
    let over = OVERRIDES.lock().ok().and_then(|o| o.get(name).cloned());
    let saved = || if secrets::is_secret(name) { secrets::read(&secrets::target(name)).or_else(|| saved_env(name)) } else { saved_env(name) };
    resolve(over, || std::env::var(name).ok(), saved)
}

/// Every name that may hold one of Foxy's own keys.
fn key_names() -> Vec<&'static str> {
    std::iter::once(secrets::ACTIVE).chain(PROVIDERS.iter().map(|p| p.var)).filter(|n| secrets::is_secret(n)).collect()
}

/// The real stores, for [`secrets::migrate`].
struct Real;

impl secrets::Stores for Real {
    fn env(&self, name: &str) -> Option<String> {
        saved_env(name)
    }
    fn remove_env(&mut self, name: &str) -> Result<()> {
        write_saved_env(name, None)
    }
    fn cred(&self, target: &str) -> Option<String> {
        secrets::read(target)
    }
    fn put_cred(&mut self, target: &str, secret: &str) -> Result<()> {
        secrets::write(target, secret)
    }
}

/// Move keys saved in plain text by older versions into Credential Manager (once; quick when there is nothing to
/// move). Returns how many moved.
pub fn migrate_keys() -> usize {
    let moved = secrets::migrate(&key_names(), &mut Real);
    if !moved.is_empty() {
        std::thread::spawn(broadcast_environment_change);
    }
    moved.len()
}

/// A setting as saved (this run's saves, else the saved environment), ignoring the process environment (which
/// the chat's mode switch changes for this process).
pub fn saved_value(name: &str) -> Option<String> {
    let over = OVERRIDES.lock().ok().and_then(|o| o.get(name).cloned());
    resolve(over, || None, || saved_env(name))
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

/// The wake word is on unless turned off. The spotter sleeps behind a noise gate: measured on a quiet PC it
/// costs well under 1% of one core while idle (about 1.5% while someone talks), so it can be on by default.
pub const WAKE_WORD_DEFAULT: bool = true;

/// FOXY_WAKE_WORD read from a lookup: "1"/"0" (yes/no, on/off), else [`WAKE_WORD_DEFAULT`].
fn wake_word_from(v: Option<String>) -> bool {
    match v.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
        Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
        _ => WAKE_WORD_DEFAULT,
    }
}

/// Saying "Foxy" starts listening (Settings › Voice).
pub fn wake_word() -> bool {
    wake_word_from(get("FOXY_WAKE_WORD"))
}

/// What the Settings window shows, from a lookup. Keys are only reported as present, never copied. `hotkey` and
/// `voice_hotkey` are the shortcuts registered right now.
pub fn settings_from(lookup: impl Fn(&str) -> Option<String>, fox_size: FoxSize, hotkey: String, voice_hotkey: String) -> Settings {
    let get = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
    let theme = get("FOXY_THEME").map(|t| t.trim().to_ascii_lowercase()).filter(|t| t == "dark" || t == "light");
    let base_url: String = get("FOXY_BASE_URL").unwrap_or_else(|| DEFAULT_BASE_URL.into()).trim_end_matches('/').into();
    let has_key = ACTIVE_KEYS.iter().any(|k| get(k).is_some());
    // Providers with a stored key, and the active one when it has a key (settings from before per-provider keys).
    let active = PROVIDERS[providers::detect(&base_url)].id;
    let mut keys: Vec<String> = PROVIDERS.iter().filter(|p| get(p.var).is_some()).map(|p| p.id.to_string()).collect();
    if has_key && !keys.iter().any(|k| k == active) {
        keys.push(active.to_string());
    }
    Settings {
        base_url,
        model: get("FOXY_MODEL").unwrap_or_else(|| DEFAULT_MODEL.into()),
        has_key,
        new_key: None,
        keys,
        api_style: get("FOXY_API_STYLE").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default(),
        effort: get("FOXY_REASONING").map(|e| e.trim().to_ascii_lowercase()).unwrap_or_default(),
        fox_size,
        theme: theme.unwrap_or_else(|| "system".into()),
        full_access: truthy(get("FOXY_FULL_ACCESS")),
        shared_cursor: foxy_core::ghost::enabled_from(get("FOXY_SHARED_CURSOR").as_deref()),
        hotkey,
        voice_hotkey,
        wake_word: wake_word_from(get("FOXY_WAKE_WORD")),
        language: language_from(get("FOXY_LANGUAGE").as_deref()).code().to_string(),
        sounds: foxy_face::sound::enabled_from(get("FOXY_SOUNDS").as_deref()),
        sound_volume: foxy_face::sound::volume_from(get("FOXY_SOUND_VOLUME").as_deref()),
        wake_phrase: foxy_voice::keyword::phrase_from(get("FOXY_WAKE_PHRASE").as_deref()),
        wake_sensitivity: foxy_voice::keyword::sensitivity_from(get("FOXY_WAKE_SENSITIVITY").as_deref()),
        speak_replies: truthy(get("FOXY_SPEAK_REPLIES")),
        voice_model: foxy_voice::models::chosen_from(get("FOXY_VOICE_MODEL").as_deref()).id.to_string(),
        mode: mode_from(get("FOXY_MODE").as_deref()),
        disclosed: get("FOXY_DISCLOSED").unwrap_or_default(),
    }
}

/// How Foxy works (the chat header's switch): "ask" (the default), "background", "drive" or "guide".
pub fn mode_from(v: Option<&str>) -> Mode {
    Mode::from_code(v)
}

/// The way Foxy works now.
pub fn mode() -> Mode {
    mode_from(get("FOXY_MODE").as_deref())
}

/// The interface language a FOXY_LANGUAGE value asks for: an installer code ("fr", "zhtw"), a BCP-47 tag
/// ("pt-BR"), or "auto" (also when missing or unknown) for the Windows display language.
pub fn language_from(v: Option<&str>) -> foxy_core::i18n::Lang {
    foxy_core::i18n::from_setting(v)
}

/// Use the saved interface language from now on (call before showing anything).
pub fn apply_language() {
    foxy_core::i18n::set(language_from(get("FOXY_LANGUAGE").as_deref()));
}

/// The settings now, with the shortcuts `face` has registered.
pub fn current(face: &Face) -> Settings {
    settings_from(get, foxy_face::fox_size(), face.hotkey(), face.voice_hotkey())
}

/// Where the active key may be, in the order [`ModelConfig`] reads them.
const ACTIVE_KEYS: [&str; 3] = ["FOXY_API_KEY", "GROQ_API_KEY", "OPENAI_API_KEY"];

/// What to store for `s` (see [`changes_from`]), over the current values.
pub fn changes(s: &Settings) -> Vec<Change> {
    changes_from(s, get)
}

/// What to store for `s`, given the current values in `lookup`. A typed key becomes the active key and its
/// provider's key. Without one, switching to a provider whose key is stored makes that key active again, and the
/// active key of an unchanged provider is copied to its own slot (so it survives a later switch). Cloud voice
/// settings left by older versions are removed.
pub fn changes_from(s: &Settings, lookup: impl Fn(&str) -> Option<String>) -> Vec<Change> {
    let get = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
    let opt = |v: &str| Some(v.trim().to_string()).filter(|v| !v.is_empty());
    let url = |v: &str| opt(v.trim().trim_end_matches('/'));
    let mut out: Vec<Change> = vec![
        ("FOXY_BASE_URL", url(&s.base_url)),
        ("FOXY_MODEL", opt(&s.model)),
        ("FOXY_REASONING", opt(&s.effort.to_ascii_lowercase())),
        ("FOXY_FOX_SIZE", Some(s.fox_size.label().to_string())),
        ("FOXY_THEME", opt(&s.theme).filter(|t| t != "system")),
        ("FOXY_FULL_ACCESS", s.full_access.then(|| "1".to_string())),
        // On is the default: only "off" is stored.
        ("FOXY_SHARED_CURSOR", (!s.shared_cursor).then(|| "0".to_string())),
        ("FOXY_HOTKEY", opt(&s.hotkey)),
        ("FOXY_VOICE_HOTKEY", opt(&s.voice_hotkey)),
        // Stored only when it differs from the default, so a later default still reaches untouched installs.
        ("FOXY_WAKE_WORD", (s.wake_word != WAKE_WORD_DEFAULT).then(|| if s.wake_word { "1" } else { "0" }.to_string())),
        ("FOXY_API_STYLE", opt(&s.api_style.to_ascii_lowercase())),
        // Defaults are not written down (a later default still reaches untouched installs).
        ("FOXY_SOUNDS", (!s.sounds).then(|| "0".to_string())),
        ("FOXY_SOUND_VOLUME", (s.sound_volume != foxy_face::sound::DEFAULT_VOLUME).then(|| s.sound_volume.min(100).to_string())),
        ("FOXY_WAKE_PHRASE", opt(&s.wake_phrase).filter(|p| !p.eq_ignore_ascii_case(foxy_voice::keyword::DEFAULT_PHRASE))),
        ("FOXY_WAKE_SENSITIVITY", (s.wake_sensitivity != foxy_voice::keyword::DEFAULT_SENSITIVITY).then(|| s.wake_sensitivity.min(100).to_string())),
        ("FOXY_SPEAK_REPLIES", s.speak_replies.then(|| "1".to_string())),
        ("FOXY_VOICE_MODEL", opt(&s.voice_model).filter(|m| m != foxy_voice::models::DEFAULT)),
        ("FOXY_DISCLOSED", opt(&s.disclosed)),
    ];
    // "auto" is stored too (not removed): the installer only writes its language when the value is missing.
    if !s.language.trim().is_empty() {
        out.push(("FOXY_LANGUAGE", Some(language_from(Some(&s.language)).code().to_string())));
    }
    let provider = &PROVIDERS[providers::detect(&s.base_url)];
    let saved_base = get("FOXY_BASE_URL").unwrap_or_else(|| DEFAULT_BASE_URL.into());
    let same_provider = providers::detect(&saved_base) == providers::detect(&s.base_url);
    let active = ACTIVE_KEYS.iter().find_map(|k| get(k));
    match s.new_key.as_deref().and_then(opt) {
        Some(k) => {
            out.push(("FOXY_API_KEY", Some(k.clone())));
            out.push((provider.var, Some(k)));
        }
        None => match get(provider.var) {
            Some(stored) if active.as_deref() != Some(stored.as_str()) => out.push(("FOXY_API_KEY", Some(stored))),
            Some(_) => {}
            None => {
                if same_provider && let Some(k) = active {
                    out.push((provider.var, Some(k)));
                }
            }
        },
    }
    out.extend(STALE.iter().map(|&name| (name, None)));
    out
}

/// Store `changes` (keys in Credential Manager, the rest in HKCU\Environment), apply them to this process, and
/// tell other apps (new shells) about it.
pub fn save(changes: &[Change]) -> Result<()> {
    let mut first_err = None;
    for (name, value) in changes {
        let stored = if secrets::is_secret(name) { save_key(name, value.as_deref()) } else { write_saved_env(name, value.as_deref()) };
        if let Err(e) = stored {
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

/// A key goes to Credential Manager; a plain-text copy left by an older version is removed once it reads back.
fn save_key(name: &str, value: Option<&str>) -> Result<()> {
    let target = secrets::target(name);
    match value {
        Some(v) => {
            secrets::write(&target, v)?;
            if secrets::read(&target).as_deref() != Some(v) {
                bail!("couldn't read the key back from Windows Credential Manager");
            }
        }
        None => secrets::delete(&target)?,
    }
    write_saved_env(name, None)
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
    "FOXY_VOICE_HOTKEY",
    "FOXY_FOX_SIZE",
    "FOXY_REASONING",
    "FOXY_LANGUAGE",
    "FOXY_SOUNDS",
    "FOXY_SOUND_VOLUME",
    "FOXY_WAKE_PHRASE",
    "FOXY_WAKE_SENSITIVITY",
    "FOXY_SPEAK_REPLIES",
    "FOXY_VOICE_MODEL",
    "FOXY_MODE",
    "FOXY_KNOWLEDGE",
    "FOXY_KNOWLEDGE_DIR",
    "FOXY_WEB_LOOKUP",
    "FOXY_LEARN",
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
        let s = settings_from(env(&[("GROQ_API_KEY", "gsk-secret")]), FoxSize::Large, "Ctrl+Alt+F".into(), "Ctrl+Alt+Space".into());
        assert!(s.has_key);
        assert_eq!(s.new_key, None);
        assert!(!format!("{s:?}").contains("secret"));
        assert_eq!(s.base_url, DEFAULT_BASE_URL);
        assert_eq!(s.model, DEFAULT_MODEL);
        assert_eq!((s.hotkey.as_str(), s.voice_hotkey.as_str()), ("Ctrl+Alt+F", "Ctrl+Alt+Space"));
        assert_eq!(s.theme, "system");
        assert!(!s.full_access);
        assert!(s.shared_cursor, "the shared cursor is on by default");
        assert!(!settings_from(env(&[]), FoxSize::Medium, String::new(), String::new()).has_key);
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
            ("FOXY_LANGUAGE", "pt-BR"),
        ]);
        let s = settings_from(&saved, FoxSize::Small, "Win+Shift+F".into(), "Ctrl+Alt+V".into());
        assert_eq!(s.base_url, "https://api.anthropic.com/v1");
        assert_eq!(s.effort, "high");
        assert!(s.full_access);
        let ch = changes_from(&s, &saved);
        let get = |k: &str| ch.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(get("FOXY_API_KEY"), None, "no key typed: the saved key is left alone");
        assert_eq!(get("FOXY_BASE_URL"), Some(Some("https://api.anthropic.com/v1".into())));
        assert_eq!(get("FOXY_REASONING"), Some(Some("high".into())));
        assert_eq!(get("FOXY_THEME"), Some(Some("dark".into())));
        assert_eq!(get("FOXY_FULL_ACCESS"), Some(Some("1".into())));
        assert!(!s.shared_cursor);
        assert_eq!(get("FOXY_SHARED_CURSOR"), Some(Some("0".into())));
        assert_eq!(get("FOXY_FOX_SIZE"), Some(Some("small".into())));
        assert_eq!(get("FOXY_HOTKEY"), Some(Some("Win+Shift+F".into())));
        assert_eq!(get("FOXY_VOICE_HOTKEY"), Some(Some("Ctrl+Alt+V".into())));
        assert_eq!(s.language, "ptbr", "a BCP-47 tag reads as the installer's code");
        assert_eq!(get("FOXY_LANGUAGE"), Some(Some("ptbr".into())));
        // Applying the changes over the saved values gives the same Settings back.
        let after = settings_from(|k| lookup_with(&ch, k, &saved), FoxSize::Small, "Win+Shift+F".into(), "Ctrl+Alt+V".into());
        assert_eq!(after, s);
    }

    #[test]
    fn changes_write_typed_keys() {
        let s = Settings { new_key: Some("  sk-new ".into()), theme: "system".into(), full_access: false, shared_cursor: true, ..Default::default() };
        let ch = changes_from(&s, env(&[]));
        assert!(ch.contains(&("FOXY_SHARED_CURSOR", None)), "on is the default, nothing stored");
        assert!(ch.contains(&("FOXY_API_KEY", Some("sk-new".into()))));
        assert!(ch.contains(&("FOXY_THEME", None)));
        assert!(ch.contains(&("FOXY_FULL_ACCESS", None)));
        assert!(ch.contains(&("FOXY_VOICE_HOTKEY", None)), "no voice shortcut: the default is used");
    }

    #[test]
    fn the_language_is_automatic_unless_set() {
        let s = settings_from(env(&[]), FoxSize::Medium, String::new(), String::new());
        assert_eq!(s.language, "auto");
        assert!(changes_from(&s, env(&[])).contains(&("FOXY_LANGUAGE", Some("auto".into()))), "kept, so a reinstall keeps it");
        let fr = settings_from(env(&[("FOXY_LANGUAGE", "fr")]), FoxSize::Medium, String::new(), String::new());
        assert_eq!(fr.language, "fr");
        let odd = settings_from(env(&[("FOXY_LANGUAGE", "klingon")]), FoxSize::Medium, String::new(), String::new());
        assert_eq!(odd.language, "auto", "an unknown value means the Windows language");
        let untouched = Settings { language: String::new(), ..s };
        assert!(!changes_from(&untouched, env(&[])).iter().any(|(n, _)| *n == "FOXY_LANGUAGE"), "no choice made: nothing written");
    }

    #[test]
    fn the_wake_word_follows_its_default_unless_set() {
        let s = settings_from(env(&[]), FoxSize::Medium, String::new(), String::new());
        assert_eq!(s.wake_word, WAKE_WORD_DEFAULT);
        let ch = changes_from(&s, env(&[]));
        assert!(ch.contains(&("FOXY_WAKE_WORD", None)), "the default is not written down");
        let flipped = Settings { wake_word: !WAKE_WORD_DEFAULT, ..s };
        let ch = changes_from(&flipped, env(&[]));
        let stored = if WAKE_WORD_DEFAULT { "0" } else { "1" };
        assert!(ch.contains(&("FOXY_WAKE_WORD", Some(stored.into()))));
        let back = settings_from(|k| lookup_with(&ch, k, env(&[])), FoxSize::Medium, String::new(), String::new());
        assert_eq!(back.wake_word, !WAKE_WORD_DEFAULT);
        for (v, on) in [("off", false), ("no", false), ("0", false), ("1", true), ("On", true), ("maybe", WAKE_WORD_DEFAULT)] {
            assert_eq!(wake_word_from(Some(v.into())), on, "{v}");
        }
    }

    #[test]
    fn saving_removes_old_cloud_voice_settings_but_keeps_shared_keys() {
        let saved = env(&[
            ("GROQ_API_KEY", "gsk-1"),
            ("OPENAI_API_KEY", "sk-2"),
            ("FOXY_STT_BASE_URL", "https://api.groq.com/openai/v1"),
            ("FOXY_STT_API_KEY", "gsk-voice"),
            ("FOXY_STT_MODEL", "whisper-large-v3-turbo"),
        ]);
        let ch = changes_from(&settings_from(&saved, FoxSize::Medium, String::new(), String::new()), &saved);
        for name in ["FOXY_STT_BASE_URL", "FOXY_STT_API_KEY", "FOXY_STT_MODEL"] {
            assert!(ch.contains(&(name, None)), "{name} is removed");
        }
        assert!(!ch.iter().any(|(n, _)| *n == "GROQ_API_KEY" || *n == "OPENAI_API_KEY"), "shared keys are never touched");
        let after = |k: &str| lookup_with(&ch, k, &saved);
        assert_eq!(after("FOXY_STT_API_KEY"), None);
        assert_eq!(after("GROQ_API_KEY").as_deref(), Some("gsk-1"));
    }

    #[test]
    fn each_provider_keeps_its_key() {
        type Store = BTreeMap<String, String>;
        let apply = |store: &mut Store, ch: &[Change]| {
            for (n, v) in ch {
                match v {
                    Some(v) => store.insert(n.to_string(), v.clone()),
                    None => store.remove(*n),
                };
            }
        };
        let k = |ch: &[Change], name: &str| ch.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone());
        let load = |store: &Store| settings_from(|n| store.get(n).cloned(), FoxSize::Medium, String::new(), String::new());
        // An install from before per-provider keys: one Anthropic key, nothing else.
        let mut store: Store = [("FOXY_API_KEY", "sk-ant-1"), ("FOXY_BASE_URL", "https://api.anthropic.com/v1"), ("FOXY_MODEL", "claude-opus-5-5")]
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let s = load(&store);
        assert_eq!(s.keys, vec!["anthropic"], "the saved key belongs to the detected provider");
        assert!(!format!("{s:?}").contains("sk-ant-1"));
        // Saving untouched keeps the user's choice and files the key under Anthropic.
        let ch = changes_from(&s, |n| store.get(n).cloned());
        assert_eq!(k(&ch, "FOXY_API_KEY"), None, "the active key is left alone");
        assert_eq!(k(&ch, "FOXY_KEY_ANTHROPIC"), Some(Some("sk-ant-1".into())));
        assert_eq!(k(&ch, "FOXY_MODEL"), Some(Some("claude-opus-5-5".into())));
        assert_eq!(k(&ch, "FOXY_BASE_URL"), Some(Some("https://api.anthropic.com/v1".into())));
        apply(&mut store, &ch);
        // Switch to OpenRouter with a new key (typed or from the browser sign-in).
        let or = Settings { base_url: "https://openrouter.ai/api/v1".into(), new_key: Some("sk-or-v1-x".into()), ..load(&store) };
        let ch = changes_from(&or, |n| store.get(n).cloned());
        assert_eq!(k(&ch, "FOXY_API_KEY"), Some(Some("sk-or-v1-x".into())));
        assert_eq!(k(&ch, "FOXY_KEY_OPENROUTER"), Some(Some("sk-or-v1-x".into())));
        apply(&mut store, &ch);
        // And back to Anthropic without typing anything: its key comes back.
        let back = load(&store);
        assert!(back.keys.contains(&"anthropic".to_string()) && back.keys.contains(&"openrouter".to_string()));
        let back = Settings { base_url: "https://api.anthropic.com/v1".into(), ..back };
        let ch = changes_from(&back, |n| store.get(n).cloned());
        assert_eq!(k(&ch, "FOXY_API_KEY"), Some(Some("sk-ant-1".into())));
        apply(&mut store, &ch);
        assert_eq!(store.get("FOXY_KEY_OPENROUTER").map(String::as_str), Some("sk-or-v1-x"), "OpenRouter's key stays");
    }

    #[test]
    fn the_api_style_round_trips() {
        let saved = env(&[("FOXY_API_STYLE", "Responses"), ("FOXY_BASE_URL", "https://gw.example.com/v1")]);
        let s = settings_from(&saved, FoxSize::Medium, String::new(), String::new());
        assert_eq!(s.api_style, "responses");
        assert!(changes_from(&s, &saved).contains(&("FOXY_API_STYLE", Some("responses".into()))));
        let auto = Settings { api_style: String::new(), ..s };
        assert!(changes_from(&auto, &saved).contains(&("FOXY_API_STYLE", None)));
    }

    #[test]
    fn new_settings_round_trip_and_defaults_stay_unwritten() {
        let s = settings_from(env(&[]), FoxSize::Medium, String::new(), String::new());
        assert!(s.sounds && s.sound_volume == foxy_face::sound::DEFAULT_VOLUME);
        assert_eq!((s.wake_phrase.as_str(), s.wake_sensitivity), (foxy_voice::keyword::DEFAULT_PHRASE, foxy_voice::keyword::DEFAULT_SENSITIVITY));
        assert!(!s.speak_replies);
        assert_eq!(s.voice_model, foxy_voice::models::DEFAULT);
        assert_eq!(s.mode, Mode::AskFirst);
        let ch = changes_from(&s, env(&[]));
        for name in ["FOXY_SOUNDS", "FOXY_SOUND_VOLUME", "FOXY_WAKE_PHRASE", "FOXY_WAKE_SENSITIVITY", "FOXY_SPEAK_REPLIES", "FOXY_VOICE_MODEL"] {
            assert!(ch.contains(&(name, None)), "{name}: the default is not written down");
        }
        let saved = env(&[
            ("FOXY_SOUNDS", "off"),
            ("FOXY_SOUND_VOLUME", "35"),
            ("FOXY_WAKE_PHRASE", "Hey Foxy"),
            ("FOXY_WAKE_SENSITIVITY", "80"),
            ("FOXY_SPEAK_REPLIES", "1"),
            ("FOXY_VOICE_MODEL", "moonshine-tiny"),
            ("FOXY_MODE", "guide"),
            ("FOXY_DISCLOSED", "api.anthropic.com"),
        ]);
        let s = settings_from(&saved, FoxSize::Medium, String::new(), String::new());
        assert!(!s.sounds && s.speak_replies);
        assert_eq!((s.sound_volume, s.wake_sensitivity), (35, 80));
        assert_eq!((s.wake_phrase.as_str(), s.voice_model.as_str()), ("Hey Foxy", "moonshine-tiny"));
        assert_eq!((s.mode, s.disclosed.as_str()), (Mode::Guide, "api.anthropic.com"));
        let ch = changes_from(&s, &saved);
        let after = settings_from(|k| lookup_with(&ch, k, &saved), FoxSize::Medium, String::new(), String::new());
        assert_eq!(after, s);
        assert_eq!(mode_from(Some("nonsense")), Mode::AskFirst);
        assert!(!ch.iter().any(|(n, _)| *n == "FOXY_MODE"), "the mode is saved by the chat's switch, never by Settings");
    }

    #[test]
    fn every_provider_key_is_a_secret_and_shared_keys_are_not() {
        let names = key_names();
        assert!(names.contains(&"FOXY_API_KEY") && names.contains(&"FOXY_KEY_ANTHROPIC"));
        assert!(!names.contains(&"GROQ_API_KEY") && !names.contains(&"OPENAI_API_KEY"));
        for n in &names {
            assert!(!SETTINGS.contains(n) && !PROCESS_ENV.contains(n), "{n} never goes into an environment");
        }
    }

    #[test]
    fn typed_values_layer_over_saved_ones_for_probes() {
        let saved = env(&[("GROQ_API_KEY", "gsk-1")]);
        let ch: Vec<Change> = vec![("FOXY_BASE_URL", Some("https://api.openai.com/v1".into())), ("FOXY_API_KEY", Some("sk-2".into()))];
        let cfg = ModelConfig::from_lookup(|k| lookup_with(&ch, k, &saved)).unwrap();
        assert_eq!(cfg.base_url, "https://api.openai.com/v1");
        assert_eq!(cfg.api_key, "sk-2");
    }
}
