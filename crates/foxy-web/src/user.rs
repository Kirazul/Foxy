//! Which browser is the user's: the one web tasks use unless the user names another. Windows' default browser
//! (the https handler) is often not the one people actually use (here: Edge is the default, Zen is the one
//! open all day), so it is only the last word. The choice, strongest first:
//! 1. a browser the task names ("in Firefox", "on Chrome");
//! 2. `FOXY_USER_BROWSER` (zen, edge, chrome… or an exe path);
//! 3. use: how often Foxy found each browser in front at the start of a task (kept in HKCU\Software\Foxy),
//!    its windows open right now, and Windows' own launch counts (UserAssist);
//! 4. the default https handler.

use std::collections::HashMap;
use std::path::PathBuf;

use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW, REG_SZ,
};
use windows::core::{HSTRING, PWSTR};

/// The browser engine: what Foxy can drive and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Chromium,
    Gecko,
}

/// Browsers Foxy knows: (exe, name, engine, words a task may name it by).
const KNOWN: &[(&str, &str, Engine, &[&str])] = &[
    ("zen.exe", "Zen", Engine::Gecko, &["zen"]),
    ("firefox.exe", "Firefox", Engine::Gecko, &["firefox", "mozilla"]),
    ("librewolf.exe", "LibreWolf", Engine::Gecko, &["librewolf"]),
    ("floorp.exe", "Floorp", Engine::Gecko, &["floorp"]),
    ("waterfox.exe", "Waterfox", Engine::Gecko, &["waterfox"]),
    ("msedge.exe", "Microsoft Edge", Engine::Chromium, &["edge", "microsoft edge"]),
    ("chrome.exe", "Google Chrome", Engine::Chromium, &["chrome", "google chrome"]),
    ("brave.exe", "Brave", Engine::Chromium, &["brave"]),
    ("opera.exe", "Opera", Engine::Chromium, &["opera"]),
    ("vivaldi.exe", "Vivaldi", Engine::Chromium, &["vivaldi"]),
    ("arc.exe", "Arc", Engine::Chromium, &["arc browser"]),
];

#[derive(Clone, Debug, PartialEq)]
pub struct UserBrowser {
    pub process: String,
    pub name: String,
    pub engine: Engine,
    pub exe: Option<PathBuf>,
    /// Why this one (for the log and the model).
    pub why: String,
}

/// Is this exe (file name, any case) a browser Foxy knows?
pub fn is_browser(process: &str) -> bool {
    known(process).is_some()
}

fn known(process: &str) -> Option<&'static (&'static str, &'static str, Engine, &'static [&'static str])> {
    let p = process.to_ascii_lowercase();
    KNOWN.iter().find(|k| k.0 == p)
}

fn make(process: &str, why: String) -> Option<UserBrowser> {
    let k = known(process)?;
    Some(UserBrowser { process: k.0.to_string(), name: k.1.to_string(), engine: k.2, exe: installed().remove(k.0), why })
}

/// The browser a task names, if any ("open it in Firefox").
pub fn named_in(goal: &str) -> Option<UserBrowser> {
    let g = format!(" {} ", goal.to_lowercase().replace(['.', ',', '!', '?', '(', ')', '"', '\''], " "));
    KNOWN.iter().find(|k| k.3.iter().any(|w| g.contains(&format!(" {w} ")))).and_then(|k| make(k.0, format!("the task names {}", k.1)))
}

fn reg_string(root: HKEY, key: &str, value: Option<&str>) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let name = value.map(HSTRING::from);
    // SAFETY: buf is valid for `size` bytes; the strings live through the call.
    let status = unsafe {
        RegGetValueW(root, &HSTRING::from(key), name.as_ref().map_or(windows::core::PCWSTR::null(), |n| windows::core::PCWSTR(n.as_ptr())), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    if status.is_err() {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn open(root: HKEY, key: &str) -> Option<HKEY> {
    let mut h = HKEY::default();
    // SAFETY: h is a valid out pointer.
    unsafe { RegOpenKeyExW(root, &HSTRING::from(key), None, KEY_READ, &mut h) }.is_ok().then_some(h)
}

fn subkeys(root: HKEY, key: &str) -> Vec<String> {
    let Some(h) = open(root, key) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: name is valid for len characters.
        if unsafe { RegEnumKeyExW(h, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) }.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&name[..len as usize]));
    }
    // SAFETY: h was opened above.
    unsafe {
        let _ = RegCloseKey(h);
    }
    out
}

/// The exe path in a shell command line (`"C:\…\zen.exe" -osint -url "%1"`).
fn exe_of(command: &str) -> Option<PathBuf> {
    let c = command.trim();
    let path = if let Some(rest) = c.strip_prefix('"') { rest.split('"').next()? } else { c.split(".exe").next().map(|p| &c[..p.len() + 4])? };
    Some(PathBuf::from(path))
}

/// Installed browsers (Windows' "StartMenuInternet" registrations): exe name -> path.
pub fn installed() -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for k in subkeys(root, "SOFTWARE\\Clients\\StartMenuInternet") {
            if let Some(exe) = reg_string(root, &format!("SOFTWARE\\Clients\\StartMenuInternet\\{k}\\shell\\open\\command"), None).and_then(|c| exe_of(&c))
                && let Some(name) = exe.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase())
            {
                out.entry(name).or_insert(exe);
            }
        }
    }
    out
}

/// Windows' default browser for https links.
pub fn default_browser() -> Option<UserBrowser> {
    let prog = reg_string(HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\https\\UserChoice", Some("ProgId"))?;
    let exe = reg_string(HKEY_CLASSES_ROOT, &format!("{prog}\\shell\\open\\command"), None).and_then(|c| exe_of(&c))?;
    let process = exe.file_name()?.to_string_lossy().to_ascii_lowercase();
    let mut b = make(&process, format!("Windows' default browser ({prog})"))?;
    b.exe = Some(exe);
    Some(b)
}

fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
            _ => c,
        })
        .collect()
}

/// How many times Windows saw each browser started from the shell (UserAssist, names ROT13-encoded).
pub fn launch_counts() -> HashMap<String, u32> {
    let mut out: HashMap<String, u32> = HashMap::new();
    let base = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\UserAssist";
    for guid in subkeys(HKEY_CURRENT_USER, base) {
        let Some(h) = open(HKEY_CURRENT_USER, &format!("{base}\\{guid}\\Count")) else { continue };
        for i in 0..4000 {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            let mut data = [0u8; 128];
            let mut dlen = data.len() as u32;
            let mut kind = REG_VALUE_TYPE::default();
            // SAFETY: all buffers are valid for their stated lengths.
            let r = unsafe { RegEnumValueW(h, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, Some(&mut kind.0), Some(data.as_mut_ptr()), Some(&mut dlen)) };
            if r.is_err() {
                break;
            }
            let decoded = rot13(&String::from_utf16_lossy(&name[..len as usize])).to_ascii_lowercase();
            let file = decoded.rsplit(['\\', '/']).next().unwrap_or("").to_string();
            if is_browser(&file) && dlen >= 8 {
                *out.entry(file).or_default() += u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
            }
        }
        // SAFETY: h was opened above.
        unsafe {
            let _ = RegCloseKey(h);
        }
    }
    out
}

const TALLY_KEY: &str = "Software\\Foxy";
const TALLY_VALUE: &str = "BrowserUse";

/// Foxy's own count of which browser was in front when a task started ("zen.exe=12;msedge.exe=3").
pub fn tally() -> HashMap<String, u32> {
    reg_string(HKEY_CURRENT_USER, TALLY_KEY, Some(TALLY_VALUE))
        .unwrap_or_default()
        .split(';')
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.to_string(), v.parse().ok()?))
        })
        .collect()
}

/// Counts one more time this browser was the one in front.
pub fn note_in_front(process: &str) {
    let p = process.to_ascii_lowercase();
    if !is_browser(&p) {
        return;
    }
    let mut t = tally();
    *t.entry(p).or_default() += 1;
    let mut parts: Vec<String> = t.iter().map(|(k, v)| format!("{k}={v}")).collect();
    parts.sort();
    let text: Vec<u16> = parts.join(";").encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: text is a NUL-terminated UTF-16 string valid for its byte length.
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(TALLY_KEY), &HSTRING::from(TALLY_VALUE), REG_SZ.0, Some(text.as_ptr().cast()), (text.len() * 2) as u32);
    }
}

/// Picks the user's browser from the evidence (pure, tested): Foxy's tally of browsers in front (strongest),
/// the windows open now, Windows' launch counts, then the default.
pub fn pick(tally: &HashMap<String, u32>, open_windows: &HashMap<String, u32>, launches: &HashMap<String, u32>, default: Option<&str>) -> Option<(String, String)> {
    let mut score: HashMap<&str, f64> = HashMap::new();
    for (p, n) in tally {
        *score.entry(p).or_default() += 10.0 * *n as f64;
    }
    for (p, n) in open_windows {
        *score.entry(p).or_default() += 5.0 * (*n).min(10) as f64;
    }
    let total: u32 = launches.values().sum();
    for (p, n) in launches {
        *score.entry(p).or_default() += 20.0 * *n as f64 / total.max(1) as f64;
    }
    if let Some(d) = default {
        *score.entry(d).or_default() += 3.0;
    }
    let (best, s) = score.into_iter().filter(|(p, _)| is_browser(p)).max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(a.0)))?;
    let why = format!(
        "most used: in front at {} task starts, {} windows open now, {} launches{}",
        tally.get(best).copied().unwrap_or(0),
        open_windows.get(best).copied().unwrap_or(0),
        launches.get(best).copied().unwrap_or(0),
        if default == Some(best) { ", and Windows' default" } else { "" }
    );
    (s > 0.0).then(|| (best.to_string(), why))
}

/// The user's browser for a task (see the module notes). `open_windows`: browser exe -> its top-level windows now.
pub fn user_browser(goal: &str, open_windows: &HashMap<String, u32>) -> Option<UserBrowser> {
    if let Some(b) = named_in(goal) {
        return Some(b);
    }
    if let Ok(v) = std::env::var("FOXY_USER_BROWSER") {
        let v = v.trim().to_ascii_lowercase();
        if let Some(k) = KNOWN.iter().find(|k| k.0 == v || k.0.trim_end_matches(".exe") == v || k.3.contains(&v.as_str())) {
            return make(k.0, "FOXY_USER_BROWSER".into());
        }
        let path = PathBuf::from(&v);
        if let Some(file) = path.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase())
            && let Some(mut b) = make(&file, "FOXY_USER_BROWSER".into())
        {
            b.exe = Some(path);
            return Some(b);
        }
    }
    let default = default_browser();
    match pick(&tally(), open_windows, &launch_counts(), default.as_ref().map(|d| d.process.as_str())) {
        Some((p, why)) => make(&p, why).or(default),
        None => default,
    }
}

/// What a page in the user's browser is, read from its UI Automation table (no script runs there): a CAPTCHA or
/// bot check, a sign-in form, a canvas app. The same words as the DevTools route's notes, for the model.
pub fn page_notes(scene: &foxy_core::Scene) -> Vec<String> {
    let mut notes = Vec::new();
    if !is_browser(&scene.process) {
        return notes;
    }
    let title = scene.window_title.to_lowercase();
    let names: Vec<String> = scene.elements.iter().map(|e| e.name.to_lowercase()).collect();
    const BOT: &[&str] = &["i'm not a robot", "i am not a robot", "je ne suis pas un robot", "recaptcha", "hcaptcha", "captcha", "verify you are human", "are you a robot", "cloudflare turnstile", "security check", "vérifiez que vous êtes humain"];
    if ["just a moment", "attention required", "un instant", "verify you are human"].iter().any(|t| title.starts_with(t)) || names.iter().any(|n| BOT.iter().any(|b| n.contains(b))) {
        notes.push("a CAPTCHA / bot check: Foxy never solves these; ask the user to do it, then go on".into());
    }
    if scene.elements.iter().any(|e| e.password) {
        notes.push("a sign-in form: the user signs in themselves (Foxy never types passwords); ask them".into());
    }
    // A canvas app: one drawn box over most of the page (or nothing at all: browsers don't list an unnamed
    // canvas), little else to read; or a known canvas app by its title.
    if let Some(doc) = scene.elements.iter().find(|e| e.role == "document") {
        let area = |r: foxy_core::Rect| (r.w.max(0) as i64) * (r.h.max(0) as i64);
        let page = area(doc.rect).max(1);
        let inside = |r: foxy_core::Rect| r.x >= doc.rect.x && r.y >= doc.rect.y && r.x + r.w <= doc.rect.x + doc.rect.w && r.y + r.h <= doc.rect.y + doc.rect.h;
        let content: Vec<_> = scene.elements.iter().filter(|e| e.role != "document" && inside(e.rect)).collect();
        let big = content.iter().any(|e| matches!(e.role.as_str(), "image" | "canvas" | "graphic") && area(e.rect) * 10 > page * 4);
        let words = content.iter().filter(|e| !e.name.is_empty()).count();
        let known = ["google docs", "google sheets", "google slides", "figma", "excalidraw", "miro", "canva", "tldraw", "photopea"].iter().any(|a| title.contains(a));
        if known || (big && words < 12) {
            notes.push("drawn on a canvas: its content is not in this table; use the app's keyboard shortcuts, its accessibility mode (Google Docs: ctrl+alt+z), or see_screen".into());
        } else if content.len() < 6 && doc.rect.w > 300 && doc.rect.h > 300 {
            notes.push("almost nothing readable in this page's table: it may be drawn on a canvas or still loading; wait, or see_screen to look at it".into());
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_in_use_beats_the_default() {
        let m = |v: &[(&str, u32)]| v.iter().map(|(k, n)| (k.to_string(), *n)).collect::<HashMap<_, _>>();
        // Edge is the default, but Zen is in front and open all day.
        let (p, why) = pick(&m(&[("zen.exe", 6), ("msedge.exe", 1)]), &m(&[("zen.exe", 8)]), &m(&[("zen.exe", 40), ("msedge.exe", 5)]), Some("msedge.exe")).unwrap();
        assert_eq!(p, "zen.exe", "{why}");
        // Nothing known but the default.
        assert_eq!(pick(&m(&[]), &m(&[]), &m(&[]), Some("msedge.exe")).unwrap().0, "msedge.exe");
        assert!(pick(&m(&[]), &m(&[("notepad.exe", 3)]), &m(&[]), None).is_none());
    }

    #[test]
    fn a_task_can_name_its_browser() {
        assert_eq!(named_in("open github in Firefox please").map(|b| b.process), Some("firefox.exe".into()));
        assert_eq!(named_in("search on chrome.").map(|b| b.process), Some("chrome.exe".into()));
        assert!(named_in("arrange my desk edges").is_none());
        assert_eq!(exe_of("\"C:\\Program Files\\Zen Browser\\zen.exe\" -osint -url \"%1\""), Some(PathBuf::from("C:\\Program Files\\Zen Browser\\zen.exe")));
        assert_eq!(rot13("{6Q809377-6NS0-444O-8957-N3773S02200R}\\Mra Oebjfre\\mra.rkr"), "{6D809377-6AF0-444B-8957-A3773F02200E}\\Zen Browser\\zen.exe");
    }

    #[test]
    fn this_pc_s_registry_reads() {
        // Not asserting what is installed: only that reading the registry works and stays consistent.
        let i = installed();
        if let Some(d) = default_browser() {
            assert!(d.exe.is_some());
        }
        for p in i.keys() {
            assert!(p.ends_with(".exe"));
        }
        let _ = launch_counts();
    }

    #[test]
    fn pages_in_the_users_browser_say_what_they_are() {
        use foxy_core::{Element, Rect, Scene};
        let el = |role: &str, name: &str, rect: Rect| Element { role: role.into(), name: name.into(), rect, ..Default::default() };
        let doc = el("document", "Just a moment...", Rect::new(0, 100, 1200, 700));
        let scene = Scene { process: "zen.exe".into(), window_title: "Just a moment... — Zen".into(), elements: vec![doc.clone()], ..Default::default() };
        let notes = page_notes(&scene);
        assert!(notes.iter().any(|n| n.contains("CAPTCHA")) && notes.iter().any(|n| n.contains("canvas")), "{notes:?}");
        let mut pw = el("edit", "Password", Rect::new(10, 200, 200, 30));
        pw.password = true;
        let words: Vec<Element> = (0..20).map(|i| el("text", &format!("Line {i}"), Rect::new(10, 120 + i * 20, 300, 18))).collect();
        let mut elements = vec![el("document", "Sign in", doc.rect), pw];
        elements.extend(words);
        let notes = page_notes(&Scene { process: "chrome.exe".into(), window_title: "Sign in".into(), elements, ..Default::default() });
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("sign-in"));
        assert!(page_notes(&Scene { process: "notepad.exe".into(), ..scene }).is_empty());
    }
}
