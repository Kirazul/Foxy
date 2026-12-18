//! The PC Foxy works on: Windows version, languages, keyboard layouts, monitors, theme, default apps, the apps the
//! user uses most, tools that open faster routes (Office, PowerShell 7, winget…), power and network.
//!
//! Read in the background at start ([`warm_up`], about 50–150 ms), cached, and refreshed cheaply (power and network
//! every minute, the rest every ten minutes). The model gets one compact line in the first turn ([`summary`]); the
//! routes use it directly: "open my browser" opens the browser the user really uses ([`resolve_launch`]), typing
//! uses the target window's keyboard layout ([`match_layout`]). The browser and the search engine come from
//! `foxy_web` (`user::user_browser`, `engine`), shared with the web route.
//!
//! Privacy: the most-used apps are app names and counts only — from Windows' own UserAssist counters and, while
//! Foxy runs, the time each app spends in front ([`start_usage_tracking`]) — never window titles or files.
//! `FOXY_AWARE=0` turns all of it off (to compare).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

/// Most-used apps shown.
const MOST_USED: usize = 6;
/// How often Foxy notes the app in front.
const USAGE_TICK: Duration = Duration::from_secs(10);
/// The user counts as away (time not counted) after this long without input.
const AWAY: Duration = Duration::from_secs(90);

/// Awareness is on unless `FOXY_AWARE=0`.
pub fn enabled() -> bool {
    !matches!(std::env::var("FOXY_AWARE").unwrap_or_default().trim(), "0" | "off" | "false" | "no")
}

// ---------------------------------------------------------------- the profile

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// Registry id, e.g. "0000040C".
    pub klid: String,
    /// "French", "US".
    pub name: String,
    /// "AZERTY", "QWERTY", "QWERTZ" or "".
    pub kind: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Monitor {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// The work area (without the taskbar).
    pub work: (i32, i32, i32, i32),
    /// Scale in percent (100, 125, 150…).
    pub scale: u32,
    pub primary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DefaultApp {
    /// "browser", "mail", "pdf", "images", "video", "music", "text".
    pub kind: String,
    /// The name Windows shows ("Google Chrome").
    pub name: String,
    /// Its exe path, when known.
    pub exe: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppUse {
    /// Exe stem, lower case ("chrome").
    pub app: String,
    /// Display name ("Chrome").
    pub name: String,
    /// Seconds in front (Foxy's own count plus Windows' focus time).
    pub seconds: u64,
    /// Times started (UserAssist).
    pub runs: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// "Windows 11 Pro 25H2 (build 26300.1234)".
    pub windows: String,
    pub build: u32,
    /// "fr-FR".
    pub ui_language: String,
    /// "French".
    pub ui_language_name: String,
    /// "France".
    pub region: String,
    pub layouts: Vec<Layout>,
    pub monitors: Vec<Monitor>,
    pub dark: bool,
    pub defaults: Vec<DefaultApp>,
    /// The user's browser (see `foxy_web::user`): its name, what launches it (exe path), and why it is theirs.
    pub browser: String,
    pub browser_launch: String,
    pub browser_why: String,
    pub most_used: Vec<AppUse>,
    /// "Office 16.0.19127", "PowerShell 7", "winget", "Python", "Node.js", "Git", "Java", "WSL".
    pub tools: Vec<String>,
    /// None on a desktop without a battery.
    pub battery: Option<u8>,
    pub on_ac: bool,
    pub saver: bool,
    pub online: bool,
    pub metered: bool,
    /// Milliseconds the read took.
    pub millis: u64,
}

/// A friendlier name for well-known exe stems.
fn display_name(stem: &str) -> String {
    let known = [
        ("msedge", "Edge"), ("chrome", "Chrome"), ("firefox", "Firefox"), ("code", "VS Code"), ("winword", "Word"),
        ("excel", "Excel"), ("powerpnt", "PowerPoint"), ("outlook", "Outlook"), ("olk", "Outlook (new)"), ("explorer", "File Explorer"),
        ("windowsterminal", "Windows Terminal"), ("wt", "Windows Terminal"), ("ms-teams", "Teams"), ("notepad", "Notepad"),
        ("mspaint", "Paint"), ("systemsettings", "Settings"), ("taskmgr", "Task Manager"), ("cmd", "Command Prompt"),
        ("powershell", "PowerShell"), ("pwsh", "PowerShell 7"), ("opera_gx", "Opera GX"), ("idag64", "IDA"), ("ida64", "IDA"), ("ida", "IDA"),
    ];
    if let Some((_, n)) = known.iter().find(|(s, _)| *s == stem) {
        return (*n).to_string();
    }
    let mut c = stem.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn stem_of(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase();
    file.strip_suffix(".exe").or_else(|| file.strip_suffix(".lnk")).unwrap_or(&file).to_string()
}

/// The compact line the model gets in the first turn.
pub fn summary_line(p: &Profile, engine: &str) -> String {
    use foxy_web::engine;
    let mut parts: Vec<String> = Vec::new();
    if !p.windows.is_empty() {
        parts.push(p.windows.clone());
    }
    if !p.ui_language.is_empty() {
        let region = if p.region.is_empty() { String::new() } else { format!(", region {}", p.region) };
        parts.push(format!("Windows in {} ({}){region}: menus, buttons and settings are named in {}", p.ui_language_name, p.ui_language, p.ui_language_name));
    }
    if !p.layouts.is_empty() {
        let shown: Vec<String> = p
            .layouts
            .iter()
            .map(|l| format!("{}{}{}", l.name, if l.kind.is_empty() || l.name.contains(&l.kind) { String::new() } else { format!(" {}", l.kind) }, if l.active && p.layouts.len() > 1 { " (active)" } else { "" }))
            .collect();
        parts.push(format!("keyboard: {}", shown.join(", ")));
    }
    if !p.monitors.is_empty() {
        let m: Vec<String> = p.monitors.iter().map(|m| format!("{}x{} {}%{}", m.w, m.h, m.scale, if m.primary && p.monitors.len() > 1 { " primary" } else { "" })).collect();
        parts.push(format!("{} monitor{}: {}", p.monitors.len(), if p.monitors.len() > 1 { "s" } else { "" }, m.join(", ")));
    }
    parts.push(if p.dark { "dark theme".into() } else { "light theme".into() });
    if !p.browser.is_empty() {
        parts.push(format!("browser: {} ({}; use it unless the user names another)", p.browser, p.browser_why));
    }
    // Google is the prompt's default: only another engine is worth words.
    if engine != "google" {
        parts.push(format!("web search: {} ({}…, not Google, unless the user names another engine)", engine::name(engine), engine::url_on(engine, "")));
    }
    let others: Vec<String> = p
        .defaults
        .iter()
        .filter(|d| d.kind != "browser" && !d.name.is_empty())
        .map(|d| format!("{} {}", d.kind, d.name))
        .collect();
    if !others.is_empty() {
        parts.push(format!("default apps: {}", others.join(", ")));
    }
    let used: Vec<&str> = p.most_used.iter().take(MOST_USED).map(|a| a.name.as_str()).collect();
    if !used.is_empty() {
        parts.push(format!("most used apps: {}", used.join(", ")));
    }
    if !p.tools.is_empty() {
        parts.push(format!("installed: {}", p.tools.join(", ")));
    }
    let power = match (p.battery, p.on_ac) {
        (Some(b), true) => format!("battery {b}%, charging"),
        (Some(b), false) => format!("on battery {b}%{}", if p.saver { ", battery saver on" } else { "" }),
        (None, _) => "mains power".into(),
    };
    parts.push(power);
    parts.push(if !p.online { "offline: no internet".into() } else if p.metered { "online, metered connection (avoid big downloads)".into() } else { "online".into() });
    let mut line = format!("This PC: {}.", parts.join("; "));
    if p.layouts.iter().any(|l| l.active && l.kind == "AZERTY") {
        line.push_str(" The keyboard is AZERTY: in games, moving is Z Q S D (not W A S D); shortcuts are named by the key's letter (ctrl+z is the key labelled Z).");
    }
    line
}

// ---------------------------------------------------------------- the registry

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reg_string(root: HKEY, path: &str, name: &str) -> Option<String> {
    let (p, n) = (wide(path), wide(name));
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: the buffer is valid for `size` bytes; strings are NUL-terminated.
    let r = unsafe { RegGetValueW(root, PCWSTR(p.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    (r == ERROR_SUCCESS).then(|| {
        let len = (size as usize / 2).min(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string()
    })
}

fn reg_dword(root: HKEY, path: &str, name: &str) -> Option<u32> {
    let (p, n) = (wide(path), wide(name));
    let mut v = 0u32;
    let mut size = 4u32;
    // SAFETY: a 4-byte out value.
    let r = unsafe { RegGetValueW(root, PCWSTR(p.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut size)) };
    (r == ERROR_SUCCESS).then_some(v)
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by RegOpenKeyExW, closed once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open(root: HKEY, path: &str) -> Option<Key> {
    let p = wide(path);
    let mut k = HKEY::default();
    // SAFETY: valid path and out pointer.
    (unsafe { RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, KEY_READ, &mut k) } == ERROR_SUCCESS).then_some(Key(k))
}

fn subkeys(k: &Key) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u16; 256];
    for i in 0..512 {
        let mut len = buf.len() as u32;
        // SAFETY: the buffer and its length are valid for the call.
        if unsafe { RegEnumKeyExW(k.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) } != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

/// Every value of a key: (name, raw data).
fn values(k: &Key) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut name = vec![0u16; 1024];
    let mut data = vec![0u8; 512];
    for i in 0..4096 {
        let mut nlen = name.len() as u32;
        let mut dlen = data.len() as u32;
        let mut kind = 0u32;
        // SAFETY: buffers and lengths are valid for the call.
        let r = unsafe { RegEnumValueW(k.0, i, Some(PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut dlen)) };
        if r != ERROR_SUCCESS {
            // ERROR_MORE_DATA for one odd value: skip it, keep going.
            if r.0 == 234 {
                continue;
            }
            break;
        }
        let _ = REG_VALUE_TYPE(kind);
        out.push((String::from_utf16_lossy(&name[..nlen as usize]), data[..dlen as usize].to_vec()));
    }
    out
}

// ---------------------------------------------------------------- readers

fn read_windows() -> (String, u32) {
    const NT: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let build: u32 = reg_string(HKEY_LOCAL_MACHINE, NT, "CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0);
    let mut product = reg_string(HKEY_LOCAL_MACHINE, NT, "ProductName").unwrap_or_else(|| "Windows".into());
    // Windows 11 still reports "Windows 10" in ProductName.
    if build >= 22000 {
        product = product.replace("Windows 10", "Windows 11");
    }
    let display = reg_string(HKEY_LOCAL_MACHINE, NT, "DisplayVersion").unwrap_or_default();
    let ubr = reg_dword(HKEY_LOCAL_MACHINE, NT, "UBR").map(|u| format!(".{u}")).unwrap_or_default();
    let version = if display.is_empty() { String::new() } else { format!(" {display}") };
    (format!("{product}{version} (build {build}{ubr})"), build)
}

fn locale_info(locale: &str, kind: u32) -> String {
    use windows::Win32::Globalization::GetLocaleInfoEx;
    let l = wide(locale);
    let mut buf = [0u16; 128];
    // SAFETY: valid locale name and buffer.
    let n = unsafe { GetLocaleInfoEx(PCWSTR(l.as_ptr()), kind, Some(&mut buf)) };
    String::from_utf16_lossy(&buf[..(n.max(1) as usize - 1).min(buf.len())])
}

/// (UI language tag, its English name, the region's English name).
fn read_languages() -> (String, String, String) {
    use windows::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_SENGLISHCOUNTRYNAME, LOCALE_SENGLISHLANGUAGENAME};
    let mut buf = [0u16; 85];
    // SAFETY: plain reads into a valid buffer.
    let ui = unsafe {
        let lang = GetUserDefaultUILanguage();
        let n = LCIDToLocaleName(lang as u32, Some(&mut buf), 0);
        String::from_utf16_lossy(&buf[..(n.max(1) as usize - 1).min(buf.len())])
    };
    let mut fmt = [0u16; 85];
    // SAFETY: as above.
    let format_locale = unsafe {
        let n = GetUserDefaultLocaleName(&mut fmt);
        String::from_utf16_lossy(&fmt[..(n.max(1) as usize - 1).min(fmt.len())])
    };
    (ui.clone(), locale_info(&ui, LOCALE_SENGLISHLANGUAGENAME), locale_info(&format_locale, LOCALE_SENGLISHCOUNTRYNAME))
}

/// The layout's letter arrangement from where its A, Z and Y keys sit (scan codes).
pub fn layout_kind(scan_a: u32, scan_z: u32, scan_y: u32) -> &'static str {
    match (scan_a, scan_z, scan_y) {
        (0x10, 0x11, _) => "AZERTY",
        (0x1E, 0x15, 0x2C) => "QWERTZ",
        (0x1E, 0x2C, 0x15) => "QWERTY",
        _ => "",
    }
}

fn read_layouts() -> Vec<Layout> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        ActivateKeyboardLayout, GetKeyboardLayout, GetKeyboardLayoutList, GetKeyboardLayoutNameW, HKL, KLF_SETFORPROCESS,
        MAPVK_VK_TO_VSC, MapVirtualKeyExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let _ = KLF_SETFORPROCESS;
    // SAFETY: plain reads; the layout is switched on this (background) thread only and switched back.
    unsafe {
        let n = GetKeyboardLayoutList(None);
        let mut list = vec![HKL::default(); n.max(0) as usize];
        let n = GetKeyboardLayoutList(Some(&mut list)).max(0) as usize;
        list.truncate(n);
        let fg = GetForegroundWindow();
        let active = GetKeyboardLayout(GetWindowThreadProcessId(fg, None));
        let mine = GetKeyboardLayout(0);
        let mut out = Vec::new();
        for hkl in list {
            let mut name = [0u16; 9];
            let klid = if ActivateKeyboardLayout(hkl, Default::default()).is_ok() && GetKeyboardLayoutNameW(&mut name).is_ok() {
                String::from_utf16_lossy(&name[..8])
            } else {
                format!("{:08X}", hkl.0 as usize & 0xFFFF)
            };
            let text = reg_string(HKEY_LOCAL_MACHINE, &format!("SYSTEM\\CurrentControlSet\\Control\\Keyboard Layouts\\{klid}"), "Layout Text").unwrap_or_default();
            let scan = |vk: u32| MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC, Some(hkl));
            let kind = layout_kind(scan(b'A' as u32), scan(b'Z' as u32), scan(b'Y' as u32));
            out.push(Layout { klid, name: if text.is_empty() { format!("{:04X}", hkl.0 as usize & 0xFFFF) } else { text }, kind: kind.into(), active: hkl == active });
        }
        let _ = ActivateKeyboardLayout(mine, Default::default());
        out
    }
}

fn read_monitors() -> Vec<Monitor> {
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        // SAFETY: l is the &mut Vec passed below; the info struct is sized for the call.
        unsafe {
            let out = &mut *(l.0 as *mut Vec<Monitor>);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(m, &mut info).as_bool() {
                let (mut dx, mut dy) = (96u32, 96u32);
                let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                let r = info.rcMonitor;
                let w = info.rcWork;
                out.push(Monitor {
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                    work: (w.left, w.top, w.right - w.left, w.bottom - w.top),
                    scale: (dx * 100 + 48) / 96,
                    primary: info.dwFlags & 1 != 0,
                });
            }
        }
        BOOL(1)
    }
    let mut out: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only touches `out`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut Vec<Monitor> as isize));
    }
    out.sort_by_key(|m| (!m.primary, m.x, m.y));
    out
}

fn assoc(what: &str, protocol: bool, kind: windows::Win32::UI::Shell::ASSOCSTR) -> String {
    use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_IS_PROTOCOL, ASSOCF_NOTRUNCATE, AssocQueryStringW};
    let w = wide(what);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let flags = ASSOCF_NOTRUNCATE | ASSOCF_INIT_IGNOREUNKNOWN | if protocol { ASSOCF_IS_PROTOCOL } else { Default::default() };
    // SAFETY: valid strings and a buffer of `len` characters.
    let r = unsafe { AssocQueryStringW(flags, kind, PCWSTR(w.as_ptr()), PCWSTR::null(), Some(PWSTR(buf.as_mut_ptr())), &mut len) };
    if r.is_err() {
        return String::new();
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// The user's browser, as the web route picks it (named, `FOXY_USER_BROWSER`, use, open windows, default):
/// (name, what launches it, why).
fn read_browser() -> (String, String, String) {
    let mut open = std::collections::HashMap::new();
    for w in foxy_eyes::list_windows() {
        if foxy_web::user::is_browser(&w.process) {
            *open.entry(w.process.to_ascii_lowercase()).or_insert(0u32) += 1;
        }
    }
    match foxy_web::user::user_browser("", &open) {
        // The reason in short ("most used", "Windows' default browser"), without the counts.
        Some(b) => (b.name, b.exe.map(|e| e.display().to_string()).unwrap_or(b.process), b.why.split([':', '(']).next().unwrap_or("").trim().to_string()),
        None => Default::default(),
    }
}

fn read_defaults() -> Vec<DefaultApp> {
    use windows::Win32::UI::Shell::{ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME};
    [("browser", "https", true), ("mail", "mailto", true), ("pdf", ".pdf", false), ("images", ".jpg", false), ("video", ".mp4", false), ("music", ".mp3", false), ("text", ".txt", false)]
        .into_iter()
        .filter_map(|(kind, what, protocol)| {
            let name = assoc(what, protocol, ASSOCSTR_FRIENDLYAPPNAME);
            let exe = assoc(what, protocol, ASSOCSTR_EXECUTABLE);
            (!name.is_empty() || !exe.is_empty()).then(|| DefaultApp { kind: kind.into(), name: if name.is_empty() { display_name(&stem_of(&exe)) } else { name }, exe })
        })
        .collect()
}

/// ROT13 on ASCII letters (UserAssist value names).
pub fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
            _ => c,
        })
        .collect()
}

/// The app a UserAssist entry names, as an exe stem: "{GUID}\\Microsoft VS Code\\Code.exe" -> "code",
/// "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App" -> "windowscalculator". None for bookkeeping entries, installers
/// and documents.
pub fn userassist_app(decoded: &str) -> Option<String> {
    if decoded.starts_with("UEME_") || decoded.is_empty() {
        return None;
    }
    let last = decoded.rsplit(['\\', '/']).next().unwrap_or(decoded);
    let lower = last.to_lowercase();
    let stem = if let Some((pkg, _)) = lower.split_once('!') {
        // A packaged app id: the package's name part.
        pkg.split('_').next().unwrap_or(pkg).rsplit('.').next().unwrap_or(pkg).to_string()
    } else if let Some(s) = lower.strip_suffix(".exe").or_else(|| lower.strip_suffix(".lnk")) {
        s.to_string()
    } else if decoded.contains('\\') || lower.contains('.') {
        // A document or a file of another kind: not an app.
        return None;
    } else {
        lower.clone()
    };
    // Apps that put their process id in their id ("Verzum25872"): one app.
    let digits = stem.len() - stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let stem = if digits >= 4 && stem.len() - digits >= 3 { stem[..stem.len() - digits].to_string() } else { stem };
    let skip = ["setup", "install", "uninst", "update", "unins", "foxy", "rundll32", "msiexec", "consent", "openwith", "dllhost", "pwahelper"];
    (stem.len() >= 2 && !skip.iter().any(|s| stem.contains(s))).then_some(stem)
}

/// Firefox-family browsers (Firefox, Zen, LibreWolf, Waterfox, Floorp…) show in the taskbar under a hash of their
/// folder ("F0DC299D809B9700"): hash -> the browser's exe stem, from `Mozilla\Firefox\TaskBarIDs`.
fn mozilla_ids() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let Some(k) = open(root, "Software\\Mozilla\\Firefox\\TaskBarIDs") else { continue };
        for (dir, data) in values(&k) {
            let wide: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
            let hash = String::from_utf16_lossy(&wide).to_uppercase();
            let exes: Vec<String> = std::fs::read_dir(&dir)
                .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_lowercase()).filter_map(|n| n.strip_suffix(".exe").map(str::to_string)).collect())
                .unwrap_or_default();
            let stem = exes.iter().find(|e| foxy_web::user::is_browser(&format!("{e}.exe"))).cloned().unwrap_or_else(|| "firefox".into());
            out.entry(hash).or_insert(stem);
        }
    }
    out
}

/// Run counts and focus seconds per app from UserAssist.
fn read_userassist() -> BTreeMap<String, (u32, u64)> {
    let mut out: BTreeMap<String, (u32, u64)> = BTreeMap::new();
    let base = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\UserAssist";
    let Some(root) = open(HKEY_CURRENT_USER, base) else { return out };
    let mozilla = mozilla_ids();
    for guid in subkeys(&root) {
        let Some(k) = open(HKEY_CURRENT_USER, &format!("{base}\\{guid}\\Count")) else { continue };
        for (name, data) in values(&k) {
            let decoded = rot13(&name);
            let id = decoded.split(';').next().unwrap_or(&decoded);
            let app = match mozilla.get(&id.to_uppercase()) {
                Some(browser) => browser.clone(),
                None => match userassist_app(id) {
                    Some(a) => a,
                    None => continue,
                },
            };
            if data.len() < 16 {
                continue;
            }
            let u32_at = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
            let (runs, focus_ms) = (u32_at(4), u32_at(12));
            let e = out.entry(app).or_default();
            e.0 += runs;
            e.1 += focus_ms as u64 / 1000;
        }
    }
    out
}

fn usage_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|d| PathBuf::from(d).join("Foxy").join("usage.json"))
}

#[derive(Default, Serialize, Deserialize)]
struct UsageFile {
    /// Exe stem -> seconds in front while Foxy ran.
    apps: BTreeMap<String, u64>,
}

fn read_usage() -> BTreeMap<String, u64> {
    usage_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<UsageFile>(&b).ok()).map(|u| u.apps).unwrap_or_default()
}

/// Apps that are part of Windows' shell rather than apps the user picks.
const SHELL_APPS: &[&str] = &[
    "lockapp", "searchhost", "searchapp", "shellexperiencehost", "startmenuexperiencehost", "applicationframehost",
    "textinputhost", "shellhost", "explorer_shell", "sihost", "ctfmon", "searchui", "control", "mmc",
];

/// Most-used apps: Foxy's own foreground count plus Windows' focus time, ranked.
pub fn rank_usage(userassist: &BTreeMap<String, (u32, u64)>, tracked: &BTreeMap<String, u64>) -> Vec<AppUse> {
    let mut all: BTreeMap<String, AppUse> = BTreeMap::new();
    for (app, (runs, secs)) in userassist {
        let e = all.entry(app.clone()).or_insert_with(|| AppUse { app: app.clone(), name: display_name(app), ..Default::default() });
        e.runs += runs;
        e.seconds += secs;
    }
    for (app, secs) in tracked {
        let e = all.entry(app.clone()).or_insert_with(|| AppUse { app: app.clone(), name: display_name(app), ..Default::default() });
        // Foxy's own count is recent and exact: it weighs double.
        e.seconds += secs * 2;
    }
    let mut v: Vec<AppUse> = all.into_values().filter(|a| !SHELL_APPS.contains(&a.app.as_str()) && (a.seconds > 0 || a.runs > 0)).collect();
    v.sort_by(|a, b| (b.seconds + b.runs as u64 * 30).cmp(&(a.seconds + a.runs as u64 * 30)).then(a.app.cmp(&b.app)));
    v.truncate(12);
    v
}

fn on_path(exe: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()))
}

fn read_tools() -> Vec<String> {
    let mut out = Vec::new();
    let app_path = |exe: &str| reg_string(HKEY_LOCAL_MACHINE, &format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}"), "").is_some();
    if let Some(v) = reg_string(HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Office\\ClickToRun\\Configuration", "VersionToReport") {
        out.push(format!("Microsoft Office {v}"));
    } else if app_path("winword.exe") || app_path("excel.exe") {
        out.push("Microsoft Office".into());
    }
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
    if app_path("pwsh.exe") || std::path::Path::new(&pf).join("PowerShell\\7\\pwsh.exe").is_file() {
        out.push("PowerShell 7".into());
    }
    if std::env::var_os("LOCALAPPDATA").is_some_and(|l| PathBuf::from(l).join("Microsoft\\WindowsApps\\winget.exe").exists()) {
        out.push("winget".into());
    }
    for (exe, name) in [("python.exe", "Python"), ("node.exe", "Node.js"), ("git.exe", "Git"), ("java.exe", "Java")] {
        if on_path(exe) {
            out.push(name.into());
        }
    }
    if open(HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss").is_some_and(|k| !subkeys(&k).is_empty()) {
        out.push("WSL".into());
    }
    out
}

/// (battery percent or None, on AC, battery saver).
fn read_power() -> (Option<u8>, bool, bool) {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: a plain out struct.
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return (None, true, false);
    }
    let battery = (s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent);
    (battery, s.ACLineStatus != 0, s.SystemStatusFlag & 1 != 0)
}

/// (online, metered).
fn read_network() -> (bool, bool) {
    use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkCostType, NetworkInformation};
    // WinRT needs the thread in an apartment; this runs on a thread of its own.
    std::thread::spawn(|| {
        // SAFETY: initialises COM for this short-lived thread.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() else { return (false, false) };
        let online = profile.GetNetworkConnectivityLevel().is_ok_and(|l| l == NetworkConnectivityLevel::InternetAccess || l == NetworkConnectivityLevel::ConstrainedInternetAccess);
        let metered = profile.GetConnectionCost().and_then(|c| c.NetworkCostType()).is_ok_and(|t| t == NetworkCostType::Fixed || t == NetworkCostType::Variable);
        (online, metered)
    })
    .join()
    .unwrap_or((true, false))
}

fn read_dark() -> bool {
    reg_dword(HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", "AppsUseLightTheme") == Some(0)
}

/// Reads the whole profile now (blocking).
pub fn read() -> Profile {
    let t = Instant::now();
    let (windows, build) = read_windows();
    let (ui_language, ui_language_name, region) = read_languages();
    let (battery, on_ac, saver) = read_power();
    let (online, metered) = read_network();
    let (browser, browser_launch, browser_why) = read_browser();
    let mut p = Profile {
        windows,
        build,
        ui_language,
        ui_language_name,
        region,
        layouts: read_layouts(),
        monitors: read_monitors(),
        dark: read_dark(),
        defaults: read_defaults(),
        browser,
        browser_launch,
        browser_why,
        most_used: rank_usage(&read_userassist(), &read_usage()),
        tools: read_tools(),
        battery,
        on_ac,
        saver,
        online,
        metered,
        millis: 0,
    };
    p.millis = t.elapsed().as_millis() as u64;
    p
}

// ---------------------------------------------------------------- cache

struct Cached {
    at: Instant,
    volatile_at: Instant,
    profile: Arc<Profile>,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
static BUILDING: Mutex<bool> = Mutex::new(false);
/// The whole profile is read again after this long; power and network after [`VOLATILE`].
const STALE: Duration = Duration::from_secs(600);
const VOLATILE: Duration = Duration::from_secs(60);

/// Starts reading the profile in the background (no-op when fresh or already being read).
pub fn warm_up() {
    if !enabled() {
        return;
    }
    let fresh = CACHE.lock().ok().and_then(|c| c.as_ref().map(|c| c.at.elapsed() < STALE)).unwrap_or(false);
    if fresh {
        return;
    }
    {
        let Ok(mut b) = BUILDING.lock() else { return };
        if *b {
            return;
        }
        *b = true;
    }
    std::thread::spawn(|| {
        let p = read();
        if let Ok(mut c) = CACHE.lock() {
            *c = Some(Cached { at: Instant::now(), volatile_at: Instant::now(), profile: Arc::new(p) });
        }
        if let Ok(mut b) = BUILDING.lock() {
            *b = false;
        }
    });
}

/// The profile, waiting at most `wait` for a first read. Power and network are refreshed when a minute old.
pub fn profile(wait: Duration) -> Option<Arc<Profile>> {
    if !enabled() {
        return None;
    }
    warm_up();
    let start = Instant::now();
    loop {
        if let Ok(mut c) = CACHE.lock()
            && let Some(c) = c.as_mut()
        {
            if c.volatile_at.elapsed() >= VOLATILE {
                let mut p = (*c.profile).clone();
                (p.battery, p.on_ac, p.saver) = read_power();
                (p.online, p.metered) = read_network();
                p.layouts = read_layouts();
                c.profile = Arc::new(p);
                c.volatile_at = Instant::now();
            }
            return Some(c.profile.clone());
        }
        if start.elapsed() >= wait {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The first-turn line about this PC (None when awareness is off or the profile isn't read in time).
pub fn summary(wait: Duration) -> Option<String> {
    profile(wait).map(|p| summary_line(&p, &foxy_web::engine::search_engine()))
}

// ---------------------------------------------------------------- routes

/// What a generic app name in a launch means on this PC: "browser" / "mon navigateur" -> the user's browser, "mail"
/// -> the default mail app, and so on. None for real app names.
pub fn resolve_launch(name: &str) -> Option<String> {
    if !enabled() {
        return None;
    }
    let n = name.trim().trim_end_matches(['.', '!']).to_lowercase();
    let n = ["my ", "the ", "a ", "mon ", "ma ", "le ", "la ", "un ", "une ", "mein ", "meinen ", "den ", "mi ", "el "]
        .iter()
        .fold(n.as_str(), |a, p| a.strip_prefix(p).unwrap_or(a))
        .trim()
        .to_string();
    const BROWSER: &[&str] = &["browser", "web browser", "internet", "navigateur", "navigateur web", "browser web", "webbrowser", "navegador", "navegador web", "internet browser"];
    let kind = if BROWSER.contains(&n.as_str()) {
        "browser"
    } else if ["mail", "email", "e-mail", "mail app", "email app", "courrier", "messagerie", "boîte mail", "boite mail", "correo"].contains(&n.as_str()) {
        "mail"
    } else if ["pdf reader", "pdf viewer", "lecteur pdf", "visionneuse pdf"].contains(&n.as_str()) {
        "pdf"
    } else if ["image viewer", "photo viewer", "photos app", "visionneuse de photos", "visionneuse d'images"].contains(&n.as_str()) {
        "images"
    } else if ["video player", "lecteur vidéo", "lecteur video"].contains(&n.as_str()) {
        "video"
    } else if ["music player", "lecteur de musique", "lecteur audio"].contains(&n.as_str()) {
        "music"
    } else if ["text editor", "éditeur de texte", "editeur de texte"].contains(&n.as_str()) {
        "text"
    } else {
        return None;
    };
    let p = profile(Duration::from_millis(400))?;
    if kind == "browser" {
        return (!p.browser_launch.is_empty()).then(|| p.browser_launch.clone());
    }
    p.defaults.iter().find(|d| d.kind == kind).map(|d| if d.exe.is_empty() { d.name.clone() } else { d.exe.clone() })
}

/// Gives the calling thread the keyboard layout of `window`'s thread, so keys typed by character (scan codes,
/// shortcuts by letter) match what the user's app expects (AZERTY vs QWERTY). Returns the layout's id when it
/// switched.
pub fn match_layout(window: isize) -> Option<usize> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{ActivateKeyboardLayout, GetKeyboardLayout};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if !enabled() || window == 0 {
        return None;
    }
    // SAFETY: reads the target thread's layout and switches only this thread's.
    unsafe {
        let tid = GetWindowThreadProcessId(HWND(window as *mut _), None);
        if tid == 0 {
            return None;
        }
        let theirs = GetKeyboardLayout(tid);
        if theirs.is_invalid() || theirs == GetKeyboardLayout(0) {
            return None;
        }
        ActivateKeyboardLayout(theirs, Default::default()).ok()?;
        Some(theirs.0 as usize)
    }
}

// ---------------------------------------------------------------- search engine

pub use foxy_web::engine::search_engine;

/// Learns a lasting search-engine preference from what the user said (see `foxy_web::engine`).
pub fn learn_from(text: &str) {
    if enabled() {
        foxy_web::engine::learn_from(text);
    }
}

// ---------------------------------------------------------------- usage tracking

static TRACKING: Mutex<bool> = Mutex::new(false);

/// While Foxy runs, notes every [`USAGE_TICK`] which app is in front (exe name only) when the user is at the PC,
/// and saves the totals every few minutes to `%LOCALAPPDATA%\Foxy\usage.json`. Once per process.
pub fn start_usage_tracking() {
    if !enabled() {
        return;
    }
    {
        let Ok(mut t) = TRACKING.lock() else { return };
        if *t {
            return;
        }
        *t = true;
    }
    warm_up();
    std::thread::spawn(|| {
        let mut pending: BTreeMap<String, u64> = BTreeMap::new();
        let mut last_save = Instant::now();
        loop {
            std::thread::sleep(USAGE_TICK);
            if let Some(app) = front_app() {
                *pending.entry(app).or_default() += USAGE_TICK.as_secs();
            }
            if last_save.elapsed() >= Duration::from_secs(300) && !pending.is_empty() {
                save_usage(std::mem::take(&mut pending));
                last_save = Instant::now();
            }
        }
    });
}

/// The exe stem of the app in front, when the user is at the PC (input in the last [`AWAY`]).
fn front_app() -> Option<String> {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: plain reads.
    let idle_ms = unsafe {
        if !GetLastInputInfo(&mut li).as_bool() {
            return None;
        }
        GetTickCount().wrapping_sub(li.dwTime)
    };
    if idle_ms as u128 > AWAY.as_millis() {
        return None;
    }
    let w = foxy_eyes::target_window()?;
    let stem = stem_of(&w.process);
    (!stem.is_empty() && !SHELL_APPS.contains(&stem.as_str()) && stem != "foxy").then_some(stem)
}

fn save_usage(add: BTreeMap<String, u64>) {
    let Some(path) = usage_path() else { return };
    let mut file = UsageFile { apps: read_usage() };
    for (app, secs) in add {
        *file.apps.entry(app).or_default() += secs;
    }
    // Bounded: the 200 most used apps.
    if file.apps.len() > 200 {
        let mut v: Vec<(String, u64)> = file.apps.into_iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        v.truncate(200);
        file.apps = v.into_iter().collect();
    }
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")));
    if let Ok(b) = serde_json::to_vec(&file) {
        let _ = std::fs::write(path, b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn userassist_names_become_apps_without_paths() {
        assert_eq!(rot13("Pbqr.rkr"), "Code.exe");
        assert_eq!(userassist_app("{6D809377-6AF0-444B-8957-A3773F02200E}\\Microsoft VS Code\\Code.exe").as_deref(), Some("code"));
        assert_eq!(userassist_app("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App").as_deref(), Some("windowscalculator"));
        assert_eq!(userassist_app("C:\\Users\\me\\Downloads\\ChromeSetup.exe"), None, "installers");
        assert_eq!(userassist_app("C:\\Users\\me\\Desktop\\taxes.pdf"), None, "documents");
        assert_eq!(userassist_app("UEME_CTLSESSION"), None);
        assert_eq!(userassist_app("Chrome").as_deref(), Some("chrome"));
        assert_eq!(userassist_app("Verzum25872").as_deref(), Some("verzum"), "process ids in app ids");
        assert_eq!(userassist_app("Win32").as_deref(), Some("win32"), "short numbers stay");
    }

    #[test]
    fn keyboard_kind_comes_from_key_positions() {
        assert_eq!(layout_kind(0x10, 0x11, 0x15), "AZERTY");
        assert_eq!(layout_kind(0x1E, 0x2C, 0x15), "QWERTY");
        assert_eq!(layout_kind(0x1E, 0x15, 0x2C), "QWERTZ");
        assert_eq!(layout_kind(0x1E, 0x27, 0x14), "");
    }

    fn profile() -> Profile {
        Profile {
            windows: "Windows 11 Pro 25H2 (build 26300.1)".into(),
            ui_language: "fr-FR".into(),
            ui_language_name: "French".into(),
            region: "France".into(),
            layouts: vec![Layout { klid: "0000040C".into(), name: "French".into(), kind: "AZERTY".into(), active: true }],
            monitors: vec![Monitor { w: 1920, h: 1080, scale: 100, primary: true, ..Default::default() }],
            dark: true,
            defaults: vec![
                DefaultApp { kind: "browser".into(), name: "Microsoft Edge".into(), exe: "C:\\x\\msedge.exe".into() },
                DefaultApp { kind: "pdf".into(), name: "Microsoft Edge".into(), exe: "C:\\x\\msedge.exe".into() },
            ],
            most_used: vec![
                AppUse { app: "discord".into(), name: "Discord".into(), seconds: 9000, runs: 3 },
                AppUse { app: "zen".into(), name: "Zen".into(), seconds: 8000, runs: 40 },
            ],
            browser: "Zen".into(),
            browser_launch: "C:\\Program Files\\Zen Browser\\zen.exe".into(),
            browser_why: "used most".into(),
            tools: vec!["winget".into()],
            on_ac: true,
            online: true,
            ..Default::default()
        }
    }

    #[test]
    fn summary_line_says_what_matters_compactly() {
        let s = summary_line(&profile(), "google");
        for want in ["Windows 11 Pro", "French (fr-FR)", "French AZERTY", "1920x1080 100%", "dark theme", "browser: Zen (used most", "pdf Microsoft Edge", "most used apps: Discord, Zen", "winget", "online", "Z Q S D"] {
            assert!(s.contains(want), "missing {want:?} in {s}");
        }
        assert!(!s.contains("web search"), "Google is the default: no words for it");
        assert!(summary_line(&profile(), "bing").contains("web search: Bing (https://www.bing.com/search?q=…"));
        assert!(s.len() < 900, "{} chars", s.len());
    }

    #[test]
    fn usage_ranks_foxys_count_and_windows_focus_time() {
        let mut ua = BTreeMap::new();
        ua.insert("notepad".to_string(), (50u32, 100u64));
        ua.insert("chrome".to_string(), (5u32, 20_000u64));
        ua.insert("searchhost".to_string(), (500u32, 99_999u64));
        let mut tracked = BTreeMap::new();
        tracked.insert("code".to_string(), 30_000u64);
        let r = rank_usage(&ua, &tracked);
        let names: Vec<&str> = r.iter().map(|a| a.app.as_str()).collect();
        assert_eq!(names, ["code", "chrome", "notepad"], "shell parts are left out");
        assert_eq!(r[0].name, "VS Code");
    }

    #[test]
    fn generic_names_resolve_only_when_generic() {
        assert_eq!(resolve_launch("notepad"), None);
        assert_eq!(resolve_launch("spotify"), None);
    }

    #[test]
    fn reads_this_pc_quickly() {
        let p = read();
        println!("{} ms\n{}\nbrowser launch {}", p.millis, summary_line(&p, "google"), p.browser_launch);
        assert!(p.build > 0 && !p.ui_language.is_empty());
        assert!(!p.monitors.is_empty() && !p.layouts.is_empty());
        assert!(p.millis < 3000);
    }
}
