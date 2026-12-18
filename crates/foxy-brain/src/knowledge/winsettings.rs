//! Reading the current value of a Windows setting directly, the way the Settings app does (read only).
//!
//! Each setting id (`SystemSettings_Personalize_Color_ColorMode`…) has a handler DLL in the registry
//! (`HKLM\SOFTWARE\Microsoft\SystemSettings\SettingId\<id>\DllPath`). Every handler exports an undocumented
//! `HRESULT GetSetting(HSTRING id, ISettingItem** item)`; `ISettingItem` is an `IInspectable` whose slots are
//! (found by reverse engineering on build 26300): 6 Id, 7 Type, 8 IsSetByGroupPolicy, 9 IsEnabled, 10 IsApplicable,
//! 11 Description, 12 IsUpdating, 13 GetValue(name, out IInspectable), 14 SetValue, 15 GetProperty,
//! 16 SetProperty, 17 Invoke. Only slots 7-13 are used here: nothing is ever changed.
//!
//! A handler can crash its host process, so Foxy reads in a short-lived child process (`foxy.exe
//! --read-setting <id>`, see [`read_isolated`]) with a time limit; [`read`] is what that child runs.
//! Changing a setting stays with the Settings page (its deep link) and the screen until writes are approved:
//! [`Change`] is the shape a guarded `set` will take.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use windows::Foundation::{IPropertyValue, PropertyType};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{GUID, HRESULT, HSTRING, IInspectable, Interface, PCSTR, PCWSTR};

/// The kinds of setting, by ISettingItem::Type.
const TYPES: [&str; 9] = ["Custom", "DisplayString", "LabeledString", "Boolean", "Range", "String", "List", "Action", "SettingCollection"];
/// How long the child process may take when the model asks (the first turn waits less, see `knowledge`).
pub const CHILD_LIMIT: Duration = Duration::from_secs(4);
/// How long a handler may stay "updating" (loading its value in the background).
const UPDATING_LIMIT: Duration = Duration::from_millis(700);

/// A future change of a setting, to be checked by the guard before it runs (not implemented: settings are changed
/// through their page today).
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub id: String,
    pub value: Value,
}

type GetSetting = unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT;

/// Calls slot `slot` of `obj` taking one out pointer of type `T`.
///
/// # Safety
/// `obj` must be a live COM object whose vtable has at least `slot + 1` entries and whose slot has the signature
/// `HRESULT(this, *mut T)`.
unsafe fn get<T: Default>(obj: &IInspectable, slot: usize) -> Option<T> {
    // SAFETY: per the function's contract.
    unsafe {
        let this = obj.as_raw();
        let vtable = *(this as *const *const usize);
        let f: unsafe extern "system" fn(*mut core::ffi::c_void, *mut T) -> HRESULT = std::mem::transmute(*vtable.add(slot));
        let mut out = T::default();
        f(this, &mut out).is_ok().then_some(out)
    }
}

/// ISettingItem::GetValue(name).
///
/// # Safety
/// `item` must be a live ISettingItem.
unsafe fn get_value(item: &IInspectable, name: &str) -> Option<IInspectable> {
    // SAFETY: slot 13 is GetValue(HSTRING, IInspectable**) on ISettingItem.
    unsafe {
        let this = item.as_raw();
        let vtable = *(this as *const *const usize);
        let f: unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT =
            std::mem::transmute(*vtable.add(13));
        let h = HSTRING::from(name);
        let mut out = std::ptr::null_mut();
        if f(this, std::mem::transmute_copy(&h), &mut out).is_err() || out.is_null() {
            return None;
        }
        Some(IInspectable::from_raw(out))
    }
}

/// A boxed WinRT value as JSON (numbers, booleans, strings; a list of them for vectors).
fn to_json(v: &IInspectable) -> Value {
    if let Ok(p) = v.cast::<IPropertyValue>() {
        let t = p.Type().unwrap_or(PropertyType::Empty);
        return match t {
            PropertyType::Boolean => p.GetBoolean().map(Value::from).unwrap_or(Value::Null),
            PropertyType::String => p.GetString().map(|s| Value::from(String::from_utf16_lossy(&s))).unwrap_or(Value::Null),
            PropertyType::UInt8 => p.GetUInt8().map(Value::from).unwrap_or(Value::Null),
            PropertyType::Int16 => p.GetInt16().map(Value::from).unwrap_or(Value::Null),
            PropertyType::UInt16 => p.GetUInt16().map(Value::from).unwrap_or(Value::Null),
            PropertyType::Int32 => p.GetInt32().map(Value::from).unwrap_or(Value::Null),
            PropertyType::UInt32 => p.GetUInt32().map(Value::from).unwrap_or(Value::Null),
            PropertyType::Int64 => p.GetInt64().map(Value::from).unwrap_or(Value::Null),
            PropertyType::UInt64 => p.GetUInt64().map(Value::from).unwrap_or(Value::Null),
            PropertyType::Single => p.GetSingle().map(|x| json!(x)).unwrap_or(Value::Null),
            PropertyType::Double => p.GetDouble().map(|x| json!(x)).unwrap_or(Value::Null),
            other => json!({ "propertyType": other.0 }),
        };
    }
    if let Ok(list) = v.cast::<windows::Foundation::Collections::IVector<IInspectable>>() {
        let n = list.Size().unwrap_or(0).min(30);
        return Value::Array((0..n).filter_map(|i| list.GetAt(i).ok()).map(|x| to_json(&x)).collect());
    }
    Value::from(v.GetRuntimeClassName().map(|s| String::from_utf16_lossy(&s)).unwrap_or_default())
}

/// Reads one setting in this process (what the child runs). Read only.
pub fn read(id: &str) -> Result<Value> {
    if !id.starts_with("SystemSettings_") && !id.starts_with("SettingsGroup") {
        bail!("not a Windows setting id: {id}");
    }
    let dll = super::live::setting_dll(id).ok_or_else(|| anyhow!("no handler registered for {id}"))?;
    // SAFETY: the DLL path comes from the registry's list of Settings handlers; the export is called with a
    // valid HSTRING and out pointer, as SystemSettings.exe calls it.
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
        let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
        let module = LoadLibraryW(PCWSTR(wide.as_ptr()))?;
        let f = GetProcAddress(module, PCSTR(c"GetSetting".as_ptr().cast())).ok_or_else(|| anyhow!("{dll} has no GetSetting"))?;
        let f: GetSetting = std::mem::transmute(f);
        let h = HSTRING::from(id);
        let mut raw = std::ptr::null_mut();
        f(std::mem::transmute_copy(&h), &mut raw).ok()?;
        if raw.is_null() {
            bail!("{id}: no setting item");
        }
        let item = IInspectable::from_raw(raw);
        let kind = get::<i32>(&item, 7).and_then(|t| TYPES.get(t as usize).copied()).unwrap_or("Unknown");
        let flag = |slot| get::<u8>(&item, slot).map(|b| b != 0);
        let description = get::<HSTRING>(&item, 11).map(|s| String::from_utf16_lossy(&s)).filter(|s| !s.is_empty());
        let start = Instant::now();
        while flag(12) == Some(true) && start.elapsed() < UPDATING_LIMIT {
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut out = json!({
            "id": id,
            "type": kind,
            "enabled": flag(9),
            "applicable": flag(10),
            "set_by_policy": flag(8),
            "description": description,
            "loading": flag(12) == Some(true),
        });
        if kind != "Action" {
            for name in ["Value", "MinValue", "MaxValue", "PossibleValues"] {
                if let Some(v) = get_value(&item, name) {
                    out[name.to_lowercase()] = to_json(&v);
                }
            }
        }
        Ok(out)
    }
}

/// Reads a setting in a child process (`exe --read-setting <id>`) so a crashing handler can't take Foxy down.
/// `exe`: foxy.exe (the running one by default); `limit`: the time it may take.
pub fn read_isolated(id: &str, exe: Option<&std::path::Path>, limit: Duration) -> Result<Value> {
    let exe = match exe {
        Some(e) => e.to_path_buf(),
        None => std::env::current_exe()?,
    };
    // Only foxy.exe knows --read-setting (not a test binary or another host).
    if !exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("foxy")) {
        bail!("reading settings needs foxy.exe");
    }
    let mut child = std::process::Command::new(&exe)
        .args(["--read-setting", id])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let mut out = String::new();
            if let Some(mut s) = child.stdout.take() {
                use std::io::Read;
                s.read_to_string(&mut out)?;
            }
            if !status.success() && out.trim().is_empty() {
                bail!("the settings handler for {id} failed ({status})");
            }
            return serde_json::from_str(out.trim()).map_err(|e| anyhow!("unreadable answer for {id}: {e}"));
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            bail!("reading {id} took too long");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The setting value in words for the model.
pub fn describe(v: &Value) -> String {
    let mut s = format!("{} ({})", v["id"].as_str().unwrap_or("?"), v["type"].as_str().unwrap_or("?"));
    if let Some(d) = v["description"].as_str() {
        s.push_str(&format!(" \"{d}\""));
    }
    if !v["value"].is_null() {
        s.push_str(&format!(": value {}", v["value"]));
    }
    if !v["minvalue"].is_null() || !v["maxvalue"].is_null() {
        s.push_str(&format!(" (range {}..{})", v["minvalue"], v["maxvalue"]));
    }
    if let Some(list) = v["possiblevalues"].as_array().filter(|l| !l.is_empty()) {
        s.push_str(&format!(", options {}", Value::Array(list.clone())));
    }
    if v["loading"] == json!(true) {
        s.push_str("; still loading (the value may be stale)");
    }
    if v["applicable"] == json!(false) {
        s.push_str("; not applicable on this PC");
    }
    if v["enabled"] == json!(false) {
        s.push_str("; greyed out");
    }
    if v["set_by_policy"] == json!(true) {
        s.push_str("; set by an organization policy");
    }
    s
}

/// The IID of IPropertyValue (kept for reference by tests).
#[allow(dead_code)]
const IID_PROPERTY_VALUE: GUID = IPropertyValue::IID;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_few_safe_settings_read_only() {
        // Handlers that the reverse engineering read safely on this build (no writes, ever).
        for id in ["SystemSettings_Personalize_Color_ColorMode", "SystemSettings_Input_Mouse_SetCursorSpeed", "SystemSettings_Developer_Mode_Setting_ShowFileExt2"] {
            if super::super::live::setting_dll(id).is_none() {
                continue;
            }
            let v = read(id).unwrap_or_else(|e| panic!("{id}: {e:#}"));
            println!("{}", describe(&v));
            assert_eq!(v["id"], id);
            assert!(!v["type"].is_null());
        }
        let speed = read("SystemSettings_Input_Mouse_SetCursorSpeed");
        if let Ok(v) = speed {
            assert_eq!((v["minvalue"].as_i64(), v["maxvalue"].as_i64()), (Some(1), Some(20)), "{v}");
        }
        assert!(read("not_a_setting").is_err());
    }
}
