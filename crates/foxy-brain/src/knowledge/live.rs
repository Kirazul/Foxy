//! Live knowledge read from this PC, so a new Windows build or an app Foxy never saw still has answers:
//!
//! - **Settings search**: every searchable setting of this Windows build, in the user's language, from Settings'
//!   own index (`%WINDIR%\ImmersiveControlPanel\Settings\AllSystemSettings_*.xml`, resource strings resolved with
//!   `SHLoadIndirectString`). Answer: search it in Settings.
//! - **Installed apps**: Start menu shortcuts (names as the user sees them) and Store apps (registry).
//! - **Protocols**: URL schemes registered on this PC (`spotify:`, `ms-teams:`, `steam:`…), a direct launch.
//! - **App atlas**: the commands of an app's menus with their shortcuts, read through UI Automation the first
//!   time it is needed (`foxy_eyes::Eyes::menu_atlas`) and cached per app version (path, size, date of its exe).
//!
//! The system sources are read once per run on a background thread ([`warm_up`]); a query never waits for them
//! (a source not ready yet is skipped), and each source has a time cap. Settings search is cached on disk per
//! Windows build and language, so later runs start with it.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::search::{DocText, Index};

/// Time cap of each system source.
const SOURCE_CAP: Duration = Duration::from_millis(1500);
/// Commands kept per app atlas.
const ATLAS_MAX: usize = 400;

/// One live entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveEntry {
    /// "settings", "app", "protocol", "atlas".
    pub source: String,
    pub name: String,
    /// More words to find it by (keywords, the app).
    pub keywords: String,
    /// What the model sees.
    pub text: String,
    /// A Windows setting's id (`SystemSettings_…`), whose value the `settings` tool can read.
    #[serde(default)]
    pub id: String,
    /// The page that shows it (`ms-settings:…`), when known.
    #[serde(default)]
    pub link: String,
}

/// Timing and size of each source (for `foxy knowledge stats` and the report).
#[derive(Clone, Debug, Default)]
pub struct SourceStats {
    pub name: &'static str,
    pub entries: usize,
    pub millis: u128,
    pub cached: bool,
}

struct Live {
    entries: Vec<LiveEntry>,
    index: Index,
    stats: Vec<SourceStats>,
}

static LIVE: OnceLock<Live> = OnceLock::new();
static STARTED: OnceLock<()> = OnceLock::new();

/// Starts reading the system sources in the background (once per run).
pub fn warm_up() {
    if STARTED.set(()).is_err() {
        return;
    }
    std::thread::spawn(|| {
        let _ = LIVE.get_or_init(load_system);
    });
}

/// The system sources, waiting at most `wait` for them (0: only if already read).
fn live(wait: Duration) -> Option<&'static Live> {
    warm_up();
    let start = Instant::now();
    loop {
        if let Some(l) = LIVE.get() {
            return Some(l);
        }
        if start.elapsed() >= wait {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Reads every system source now (blocking): for the CLI and tests.
pub fn stats(wait: Duration) -> Vec<SourceStats> {
    live(wait).map(|l| l.stats.clone()).unwrap_or_default()
}

fn load_system() -> Live {
    let mut entries = Vec::new();
    let mut stats = Vec::new();
    for (name, read) in [
        ("settings search", read_settings as fn() -> (Vec<LiveEntry>, bool)),
        ("installed apps", || (read_apps(), false)),
        ("protocols", || (read_protocols(), false)),
    ] {
        let t = Instant::now();
        let (found, cached) = read();
        stats.push(SourceStats { name, entries: found.len(), millis: t.elapsed().as_millis(), cached });
        entries.extend(found);
    }
    let index = Index::build_weighted(entries.iter().map(|e| DocText { keys: vec![e.name.as_str(), e.keywords.as_str()], app: "", body: String::new() }), 0.0);
    Live { entries, index, stats }
}

/// The best live system entries for `query` (none while the sources are still being read).
pub fn search(query: &str, k: usize) -> Vec<(f32, LiveEntry)> {
    let Some(l) = live(Duration::ZERO) else { return Vec::new() };
    l.index.search(query, k, None).into_iter().map(|s| (s.score, l.entries[s.doc].clone())).collect()
}

// ---------------------------------------------------------------- resource strings and the registry

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// An indirect string ("@{windows?ms-resource://…}", "@%SystemRoot%\…dll,-123") in the user's language.
fn indirect(s: &str) -> Option<String> {
    let src = wide(s);
    let mut buf = vec![0u16; 1024];
    // SAFETY: both buffers are valid for the call; the output length is the buffer's.
    unsafe { windows::Win32::UI::Shell::SHLoadIndirectString(windows::core::PCWSTR(src.as_ptr()), &mut buf, None) }.ok()?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let out = String::from_utf16_lossy(&buf[..n]).trim().to_string();
    (!out.is_empty() && !out.starts_with("@{")).then_some(out)
}

mod reg {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::wide;

    pub struct Key(pub HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the key was opened by RegOpenKeyExW and is closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    pub fn open(root: HKEY, path: &str) -> Option<Key> {
        let mut k = HKEY::default();
        let p = wide(path);
        // SAFETY: valid path buffer and out pointer.
        (unsafe { RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, KEY_READ, &mut k) } == ERROR_SUCCESS).then_some(Key(k))
    }

    pub fn subkeys(k: &Key) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = [0u16; 512];
        for i in 0.. {
            let mut len = buf.len() as u32;
            // SAFETY: the buffer and its length are valid for the call.
            let r = unsafe { RegEnumKeyExW(k.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        out
    }

    /// A string value ("" for the default value); None when it doesn't exist.
    pub fn string(k: &Key, name: &str) -> Option<String> {
        let n = wide(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the buffer is valid for `size` bytes.
        let r = unsafe {
            RegQueryValueExW(k.0, PCWSTR(n.as_ptr()), None, Some(&mut kind), Some(buf.as_mut_ptr().cast()), Some(&mut size))
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let len = (size as usize / 2).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string())
    }
}

// ---------------------------------------------------------------- Settings search

#[derive(Serialize, Deserialize)]
struct SettingsCache {
    key: String,
    entries: Vec<LiveEntry>,
}

/// Settings' own search index for this build: the newest `AllSystemSettings_*.xml`.
fn settings_index_file() -> Option<PathBuf> {
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let dir = PathBuf::from(windir).join("ImmersiveControlPanel").join("Settings");
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("AllSystemSettings_"))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

fn stamp(p: &Path) -> String {
    let m = std::fs::metadata(p).ok();
    let t = m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    format!("{}|{}|{t}", p.display(), m.map_or(0, |m| m.len()))
}

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(base).join("Foxy").join("knowledge"))
}

/// The text between `<tag>` and `</tag>` in `block`.
fn tag<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&format!("</{tag}>"))? + start;
    Some(&block[start..end])
}

/// Settings page -> its `ms-settings:` URIs (`data/settings_uris.tsv`, from SystemSettings.dll).
fn page_uris() -> &'static HashMap<String, Vec<String>> {
    static MAP: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for line in include_str!("../../data/settings_uris.tsv").lines().filter(|l| !l.starts_with(';')) {
            let mut parts = line.split('\t');
            let (Some(uri), Some(pages)) = (parts.next(), parts.next()) else { continue };
            for page in pages.split_whitespace() {
                map.entry(page.to_string()).or_default().push(uri.to_string());
            }
        }
        map
    })
}

/// True when two `ms-settings:` links open the same Settings page.
pub fn same_page(a: &str, b: &str) -> bool {
    let a = a.trim().trim_end_matches(':').to_ascii_lowercase();
    let b = b.trim().trim_end_matches(':').to_ascii_lowercase();
    a == b
        || page_uris().values().any(|uris| {
            uris.iter().any(|u| u.eq_ignore_ascii_case(&a)) && uris.iter().any(|u| u.eq_ignore_ascii_case(&b))
        })
}

/// The `ms-settings:` link of the first page in `pages` that has one.
pub fn link_of(pages: &[&str]) -> Option<String> {
    let map = page_uris();
    pages.iter().find_map(|p| map.get(*p).and_then(|u| u.first().cloned()))
}

/// Settings pages and settings from the index XML, resolved in the user's language (`resolve` is
/// `SHLoadIndirectString`; tests pass their own). `kind`: a setting id's type from the registry.
fn parse_settings(xml: &str, resolve: &dyn Fn(&str) -> Option<String>, kind: &dyn Fn(&str) -> Option<String>, cap: Duration) -> Vec<LiveEntry> {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for block in xml.split("<SearchableContent").skip(1) {
        if start.elapsed() > cap {
            break;
        }
        let Some(desc) = tag(block, "Description").and_then(|d| resolve(d.trim())) else { continue };
        let node = |t: &str| -> Vec<&str> {
            block.split(&format!("<Node Type=\"{t}\">")).skip(1).filter_map(|r| r.split('<').next()).collect()
        };
        let pages = node("Page");
        // The setting itself is the last one of its path (the ones before it are links to it).
        let id = node("Setting").last().map(|s| s.to_string()).unwrap_or_default();
        if !seen.insert(format!("{}|{id}", desc.to_lowercase())) {
            continue;
        }
        let keywords = tag(block, "HighKeywords").and_then(|k| resolve(k.trim())).unwrap_or_default().replace(';', " ");
        let page_words = pages.first().copied().unwrap_or_default().trim_start_matches("SettingsPage").chars().fold(String::new(), |mut s, c| {
            if c.is_uppercase() && !s.is_empty() {
                s.push(' ');
            }
            s.push(c);
            s
        });
        let link = link_of(&pages).unwrap_or_default();
        let open = if link.is_empty() { format!("open Settings and search \"{desc}\"") } else { format!("open {link} (or search \"{desc}\" in Settings)") };
        let value = match (id.is_empty(), kind(&id)) {
            (false, Some(k)) if k != "Action" => format!(" {k} setting; its current value: the settings tool, action get, id {id}."),
            _ => String::new(),
        };
        out.push(LiveEntry {
            source: "settings".into(),
            text: format!("Windows setting on this PC: \"{desc}\": {open}.{value}"),
            name: desc,
            keywords: format!("{keywords} {page_words}"),
            id,
            link,
        });
    }
    out
}

/// A setting id's type from `HKLM\SOFTWARE\Microsoft\SystemSettings\SettingId` ("Boolean", "Range", "List"…).
pub fn setting_type(id: &str) -> Option<String> {
    if id.is_empty() {
        return None;
    }
    let k = reg::open(windows::Win32::System::Registry::HKEY_LOCAL_MACHINE, &format!("SOFTWARE\\Microsoft\\SystemSettings\\SettingId\\{id}"))?;
    reg::string(&k, "Type")
}

/// A setting id's handler DLL (registry), for reading its value.
pub fn setting_dll(id: &str) -> Option<String> {
    let k = reg::open(windows::Win32::System::Registry::HKEY_LOCAL_MACHINE, &format!("SOFTWARE\\Microsoft\\SystemSettings\\SettingId\\{id}"))?;
    reg::string(&k, "DllPath")
}

fn read_settings() -> (Vec<LiveEntry>, bool) {
    let Some(file) = settings_index_file() else { return (Vec::new(), false) };
    // The language matters: the strings are resolved in the user's display language.
    let key = format!("v4|{}|{}", stamp(&file), std::env::var("FOXY_LANGUAGE").unwrap_or_default());
    let cache = cache_dir().map(|d| d.join("settings-search.json"));
    if let Some(c) = cache.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<SettingsCache>(&b).ok())
        && c.key == key
    {
        return (c.entries, true);
    }
    let Ok(xml) = std::fs::read_to_string(&file) else { return (Vec::new(), false) };
    let entries = parse_settings(xml.trim_start_matches('\u{feff}'), &indirect, &setting_type, SOURCE_CAP * 4);
    if let Some(p) = cache
        && !entries.is_empty()
    {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")));
        if let Ok(b) = serde_json::to_vec(&SettingsCache { key, entries: entries.clone() }) {
            let _ = std::fs::write(p, b);
        }
    }
    (entries, false)
}

// ---------------------------------------------------------------- installed apps

fn read_apps() -> Vec<LiveEntry> {
    let start = Instant::now();
    let mut names = BTreeSet::new();
    let roots = [std::env::var_os("ProgramData").map(PathBuf::from), std::env::var_os("APPDATA").map(PathBuf::from)];
    let mut stack: Vec<PathBuf> = roots.into_iter().flatten().map(|r| r.join("Microsoft\\Windows\\Start Menu\\Programs")).collect();
    while let Some(dir) = stack.pop() {
        if start.elapsed() > SOURCE_CAP {
            break;
        }
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url"))
                && let Some(stem) = p.file_stem()
            {
                let n = stem.to_string_lossy().to_string();
                let lower = n.to_lowercase();
                if !["uninstall", "désinstaller", "deinstall", "desinstalar", "readme", "license", "help"].iter().any(|w| lower.contains(w)) {
                    names.insert(n);
                }
            }
        }
    }
    // Store apps: their display names (resolved resource strings) from the registry.
    if let Some(k) = reg::open(windows::Win32::System::Registry::HKEY_CLASSES_ROOT, "Extensions\\ContractId\\Windows.Launch\\PackageId") {
        for pkg in reg::subkeys(&k) {
            if start.elapsed() > SOURCE_CAP {
                break;
            }
            let Some(classes) = reg::open(k.0, &format!("{pkg}\\ActivatableClassId")) else { continue };
            for class in reg::subkeys(&classes).into_iter().take(2) {
                if let Some(c) = reg::open(classes.0, &class)
                    && let Some(n) = reg::string(&c, "DisplayName").and_then(|d| if d.starts_with('@') { indirect(&d) } else { Some(d) })
                    && !n.is_empty()
                    && !n.starts_with("ms-resource")
                {
                    names.insert(n);
                }
            }
        }
    }
    names
        .into_iter()
        .map(|n| LiveEntry {
            source: "app".into(),
            text: format!("Installed on this PC: {n}. Open it with launch_app \"{n}\"."),
            keywords: "app application program open launch".into(),
            name: n,
            id: String::new(),
            link: String::new(),
        })
        .collect()
}

// ---------------------------------------------------------------- protocols

fn read_protocols() -> Vec<LiveEntry> {
    use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
    let start = Instant::now();
    let Some(root) = reg::open(HKEY_CLASSES_ROOT, "") else { return Vec::new() };
    let mut out = Vec::new();
    for name in reg::subkeys(&root) {
        if start.elapsed() > SOURCE_CAP {
            break;
        }
        // Schemes are plain names (no ".ext", no "{clsid}", no "App.Class.1").
        if name.starts_with(['.', '{', '*']) || name.contains('.') || name.len() > 40 {
            continue;
        }
        let Some(k) = reg::open(root.0, &name) else { continue };
        if reg::string(&k, "URL Protocol").is_none() {
            continue;
        }
        let label = reg::string(&k, "").unwrap_or_default();
        let label = label.trim_start_matches("URL:").trim();
        let lower = name.to_lowercase();
        if ["http", "https", "file", "ftp", "mailto", "javascript", "res", "about"].contains(&lower.as_str()) {
            continue;
        }
        let words: String = label.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
        out.push(LiveEntry {
            source: "protocol".into(),
            text: format!("Registered on this PC: {lower}: ({}). launch_app \"{lower}:\" opens it directly.", if label.is_empty() { &lower } else { label }),
            keywords: format!("{words} {}", lower.replace('-', " ")),
            name: lower,
            id: String::new(),
            link: String::new(),
        });
    }
    out
}

// ---------------------------------------------------------------- app atlas

/// One command of an app's menus, as stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AtlasCommand {
    pub path: String,
    pub keys: String,
}

#[derive(Serialize, Deserialize)]
struct AtlasFile {
    version: String,
    commands: Vec<AtlasCommand>,
}

/// The cache key of an app version: its exe's path, size and date.
pub fn app_version(exe: &str) -> String {
    stamp(Path::new(exe))
}

fn atlas_path(app: &str) -> Option<PathBuf> {
    let safe: String = app.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    cache_dir().map(|d| d.join("atlas").join(format!("{safe}.json")))
}

/// A menu entry worth keeping: not a recent file or a path (they name the user's files), nothing private.
pub fn keep_command(path: &str) -> bool {
    let last = path.rsplit(" > ").next().unwrap_or(path);
    let recent = last.split_whitespace().next().is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()) && w.len() <= 2) && last.contains(['\\', '/']);
    !recent && !last.contains(":\\") && !last.contains('\\') && !last.contains('@') && last.chars().filter(char::is_ascii_digit).count() < 6
}

/// Memory of atlases read this run (app -> commands).
static ATLASES: Mutex<Option<HashMap<String, Vec<AtlasCommand>>>> = Mutex::new(None);

/// The cached atlas of an app at this version, if any.
pub fn atlas(app: &str, version: &str) -> Option<Vec<AtlasCommand>> {
    if let Some(found) = ATLASES.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.get(app).cloned())) {
        return Some(found);
    }
    let file: AtlasFile = serde_json::from_slice(&std::fs::read(atlas_path(app)?).ok()?).ok()?;
    (file.version == version).then(|| {
        remember(app, &file.commands);
        file.commands
    })
}

fn remember(app: &str, commands: &[AtlasCommand]) {
    if let Ok(mut m) = ATLASES.lock() {
        m.get_or_insert_with(HashMap::new).insert(app.to_string(), commands.to_vec());
    }
}

/// Stores an app's atlas (filtered) for this version.
pub fn save_atlas(app: &str, version: &str, commands: Vec<AtlasCommand>) -> Vec<AtlasCommand> {
    let commands: Vec<AtlasCommand> = commands.into_iter().filter(|c| keep_command(&c.path)).take(ATLAS_MAX).collect();
    remember(app, &commands);
    if let Some(p) = atlas_path(app) {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")));
        if let Ok(b) = serde_json::to_vec_pretty(&AtlasFile { version: version.to_string(), commands: commands.clone() }) {
            let _ = std::fs::write(p, b);
        }
    }
    commands
}

/// The commands of an atlas that best match `query` (all of them, shortest paths first, when the query names
/// nothing in particular).
pub fn search_atlas(app: &str, commands: &[AtlasCommand], query: &str, k: usize) -> Vec<(f32, String)> {
    let render = |c: &AtlasCommand| if c.keys.is_empty() { format!("In {app}: {}", c.path) } else { format!("In {app}: {} ({})", c.path, c.keys) };
    let index = Index::build_weighted(commands.iter().map(|c| DocText { keys: vec![c.path.as_str()], app: "", body: c.keys.clone() }), 0.1);
    let hits = index.search(query, k, None);
    if hits.is_empty() {
        return commands.iter().filter(|c| !c.keys.is_empty()).take(k).map(|c| (0.0, render(c))).collect();
    }
    hits.into_iter().map(|s| (s.score, render(&commands[s.doc]))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_index_is_read_in_the_users_language() {
        let xml = r#"<?xml version="1.0"?><PCSettings>
          <SearchableContent><Filename>A</Filename><SettingIdentity><SettingPaths><Path><Node Type="Page">SettingsPagePowerAndBattery</Node><Node Type="Setting">SystemSettings_BatterySaver_Toggle</Node></Path></SettingPaths></SettingIdentity>
          <SettingInformation><Description>@{x?ms-resource://a/Desc}</Description><HighKeywords>@{x?ms-resource://a/Keys}</HighKeywords></SettingInformation></SearchableContent>
          <SearchableContent><Filename>B</Filename><SettingInformation><Description>@{x?ms-resource://b/Desc}</Description></SettingInformation></SearchableContent>
        </PCSettings>"#;
        let resolve = |s: &str| match s {
            "@{x?ms-resource://a/Desc}" => Some("Économiseur de batterie".to_string()),
            "@{x?ms-resource://a/Keys}" => Some("batterie;autonomie".to_string()),
            _ => None,
        };
        let kind = |id: &str| (id == "SystemSettings_BatterySaver_Toggle").then(|| "Boolean".to_string());
        let e = parse_settings(xml, &resolve, &kind, Duration::from_secs(1));
        assert_eq!(e.len(), 1, "an unresolvable entry is skipped");
        assert_eq!(e[0].name, "Économiseur de batterie");
        assert!(e[0].keywords.contains("autonomie") && e[0].keywords.contains("Power And Battery"), "{}", e[0].keywords);
        assert_eq!(e[0].id, "SystemSettings_BatterySaver_Toggle");
        assert!(e[0].link.starts_with("ms-settings:"), "{}", e[0].link);
        assert!(e[0].text.contains("action get, id SystemSettings_BatterySaver_Toggle"), "{}", e[0].text);
    }

    #[test]
    fn atlas_keeps_commands_not_the_users_files() {
        assert!(keep_command("Commands > Extract to a specified folder"));
        assert!(!keep_command("File > 1 C:\\Users\\me\\Desktop\\taxes.rar"));
        assert!(!keep_command("File > 2 C:\\...\\Eclipse.rar"));
        assert!(!keep_command("Recent > jane@example.com"));
        let cmds = vec![
            AtlasCommand { path: "Commands > Extract to a specified folder".into(), keys: "Alt+E".into() },
            AtlasCommand { path: "Commands > Add files to archive".into(), keys: "Alt+A".into() },
            AtlasCommand { path: "Tools > Repair archive".into(), keys: "Alt+R".into() },
        ];
        let hits = search_atlas("winrar", &cmds, "extraire extract the archive to a folder", 2);
        assert!(hits[0].1.contains("Extract to a specified folder (Alt+E)"), "{hits:?}");
    }

    #[test]
    fn reads_this_pcs_protocols_and_apps_quickly() {
        let t = Instant::now();
        let protocols = read_protocols();
        let apps = read_apps();
        println!("{} protocols, {} apps in {} ms", protocols.len(), apps.len(), t.elapsed().as_millis());
        assert!(protocols.iter().any(|p| p.name == "ms-settings"), "ms-settings: is registered on every Windows");
        assert!(!apps.is_empty());
        assert!(t.elapsed() < SOURCE_CAP * 3);
    }
}
