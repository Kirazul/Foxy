//! Explorer-level file actions: list a folder, create folders, copy, move, rename, and delete to the Recycle Bin.
//!
//! Copies, moves, renames and deletes go through the shell (`SHFileOperationW` with `FOF_ALLOWUNDO`) like
//! Explorer, so Ctrl+Z in Explorer undoes them and deletes land in the Recycle Bin. Nothing is overwritten unless
//! the caller passes `overwrite`, which the guard asks the user about first.
//!
//! Paths may start with a known folder by its English or French name ("Downloads\report.pdf",
//! "Téléchargements/report.pdf", "Bureau"), resolved with `SHGetKnownFolderPath`, so a Desktop moved to OneDrive
//! is still found.

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Result, bail};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FO_COPY, FO_DELETE, FO_MOVE, FO_RENAME, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FOLDERID_Desktop, FOLDERID_Documents,
    FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos, KF_FLAG_DEFAULT,
    SHFILEOPSTRUCTW, SHFileOperationW, SHGetKnownFolderPath,
};
use windows::core::{GUID, HSTRING, PCWSTR};

use crate::Outcome;

/// Known folders by their English and French names (lowercase, accents removed).
const KNOWN: &[(&[&str], GUID)] = &[
    (&["desktop", "bureau"], FOLDERID_Desktop),
    (&["documents", "mes documents", "my documents"], FOLDERID_Documents),
    (&["downloads", "telechargements"], FOLDERID_Downloads),
    (&["pictures", "images", "mes images"], FOLDERID_Pictures),
    (&["music", "musique"], FOLDERID_Music),
    (&["videos"], FOLDERID_Videos),
    (&["~", "home", "profile", "dossier personnel"], FOLDERID_Profile),
];

/// Most entries `list` shows.
pub const LIST_MAX: usize = 80;
/// Drive type of a local fixed disk (GetDriveTypeW), the only kind with a Recycle Bin for every file.
const DRIVE_FIXED: u32 = 3;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

/// Lowercase without French accents, so "Téléchargements" matches "telechargements".
pub(crate) fn fold(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

/// The real path of a known folder by its English or French name ("Bureau" -> C:\Users\me\OneDrive\Desktop).
pub fn known_folder(name: &str) -> Option<PathBuf> {
    let name = fold(name);
    let (_, id) = KNOWN.iter().find(|(names, _)| names.contains(&name.as_str()))?;
    // SAFETY: the returned string is copied, then freed with CoTaskMemFree as the API requires.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Expands `%VARS%`; unknown variables stay as written.
fn expand_vars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let var = &after[..end];
        match std::env::var(var).ok().filter(|v| !var.is_empty() && !v.is_empty()) {
            Some(value) => out.push_str(&value),
            None => out.push_str(&rest[start..start + end + 2]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// First path component and the rest ("Downloads\a\b.txt" -> ("Downloads", "a\b.txt")).
fn split_first(s: &str) -> (&str, &str) {
    match s.find(['\\', '/']) {
        Some(i) => (&s[..i], s[i + 1..].trim_start_matches(['\\', '/'])),
        None => (s, ""),
    }
}

/// A full path from what the user or model wrote: a full path, `%VARS%`, `~`, or a known folder name first
/// ("Downloads\report.pdf", "Bureau"). A path under the profile that names a localized or moved known folder
/// ("C:\Users\me\Bureau") is mapped to the real folder when it doesn't exist as written.
pub fn resolve(path: &str) -> Result<PathBuf> {
    let raw = expand_vars(path.trim().trim_matches('"').trim());
    if raw.is_empty() {
        bail!("no path given");
    }
    let p = PathBuf::from(raw.replace('/', "\\"));
    if p.is_absolute() {
        if !p.exists()
            && let Some(profile) = known_folder("profile")
            && let Ok(rest) = p.strip_prefix(&profile)
            && let Some(first) = rest.iter().next()
            && let Some(real) = known_folder(&first.to_string_lossy())
        {
            return Ok(real.join(rest.strip_prefix(first).unwrap_or(rest)));
        }
        return Ok(p);
    }
    let text = p.to_string_lossy().to_string();
    let (first, rest) = split_first(&text);
    match known_folder(first) {
        Some(base) if rest.is_empty() => Ok(base),
        Some(base) => Ok(base.join(rest)),
        None => bail!(
            "\"{path}\" is not a full path: start it with a drive (C:\\...) or a known folder (Desktop, Documents, \
             Downloads, Pictures, Music, Videos)"
        ),
    }
}

/// Where `from` ends up when copied or moved to `to`: inside `to` when it is an existing folder.
pub fn destination(from: &Path, to: &Path) -> PathBuf {
    match from.file_name() {
        Some(name) if to.is_dir() && !same_path(from, to) => to.join(name),
        _ => to.to_path_buf(),
    }
}

/// Windows paths compare without case.
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase().trim_end_matches('\\') == b.to_string_lossy().to_lowercase().trim_end_matches('\\')
}

/// The final path of a copy or move, refusing to replace an existing item without `overwrite`.
fn target(from: &Path, to: &Path, overwrite: bool) -> Result<PathBuf> {
    if !from.exists() {
        bail!("{} does not exist", from.display());
    }
    let dest = destination(from, to);
    if same_path(from, &dest) {
        bail!("{} is already there", from.display());
    }
    if dest.starts_with(from) {
        bail!("can't put {} inside itself", from.display());
    }
    if dest.exists() && !overwrite {
        bail!("{} already exists; Foxy won't replace it without asking", dest.display());
    }
    Ok(dest)
}

/// True when the operation would replace an existing file or folder (asked about before running it).
pub fn would_overwrite(from: &str, to: &str) -> bool {
    let (Ok(from), Ok(to)) = (resolve(from), resolve(to)) else {
        return false;
    };
    let dest = destination(&from, &to);
    dest.exists() && !same_path(&from, &dest)
}

/// The path a rename produces ("C:\a\old.txt", "new.txt" -> "C:\a\new.txt").
pub fn renamed(path: &Path, new_name: &str) -> Result<PathBuf> {
    let name = new_name.trim();
    if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name == "." || name == ".." {
        bail!("\"{new_name}\" is not a valid file name");
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let Some(parent) = parent else { bail!("can't rename {}", path.display()) };
    Ok(parent.join(name))
}

/// A double-NUL-terminated wide string, as SHFileOperationW wants.
fn multi_sz(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0, 0]).collect()
}

fn shell_op(func: u32, from: &Path, to: Option<&Path>, flags: FILEOPERATION_FLAGS) -> Result<()> {
    let from_w = multi_sz(from);
    let to_w = to.map(multi_sz);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: func,
        pFrom: PCWSTR(from_w.as_ptr()),
        pTo: to_w.as_ref().map_or(PCWSTR::null(), |t| PCWSTR(t.as_ptr())),
        fFlags: flags.0 as u16,
        ..Default::default()
    };
    // SAFETY: both strings are double-NUL-terminated and outlive the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        bail!("Windows refused the file operation (error 0x{code:X})");
    }
    if op.fAnyOperationsAborted.as_bool() {
        bail!("the file operation was cancelled");
    }
    Ok(())
}

/// Like Explorer: undoable, no dialogs; an existing target was already refused or approved by then.
const QUIET: FILEOPERATION_FLAGS =
    FILEOPERATION_FLAGS(FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOCONFIRMMKDIR.0 | FOF_NOERRORUI.0 | FOF_SILENT.0);
/// To the Recycle Bin. FOF_WANTNUKEWARNING makes Windows ask the user if an item can't be recycled (too big),
/// instead of deleting it for good.
const RECYCLE: FILEOPERATION_FLAGS = FILEOPERATION_FLAGS(
    FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0 | FOF_NOERRORUI.0 | FOF_SILENT.0,
);

fn describe(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => format!("{} (folder)", path.display()),
        Ok(m) => format!("{} ({})", path.display(), size(m.len())),
        Err(_) => format!("{} (missing)", path.display()),
    }
}

/// Copy a file or folder (into `to` when it is a folder).
pub fn copy(from: &str, to: &str, overwrite: bool) -> Result<Outcome> {
    let from = resolve(from)?;
    let dest = target(&from, &resolve(to)?, overwrite)?;
    shell_op(FO_COPY, &from, Some(&dest), QUIET)?;
    if !dest.exists() {
        bail!("the copy did not appear at {}", dest.display());
    }
    Ok(Outcome::new(format!("copied {} to {}", from.display(), dest.display()), format!("{} exists", describe(&dest))))
}

/// Move a file or folder (into `to` when it is a folder).
pub fn move_to(from: &str, to: &str, overwrite: bool) -> Result<Outcome> {
    let from = resolve(from)?;
    let dest = target(&from, &resolve(to)?, overwrite)?;
    shell_op(FO_MOVE, &from, Some(&dest), QUIET)?;
    if !dest.exists() || from.exists() {
        bail!("the move did not complete: {} / {}", describe(&from), describe(&dest));
    }
    Ok(Outcome::new(
        format!("moved {} to {}", from.display(), dest.display()),
        format!("{} exists and the original is gone", describe(&dest)),
    ))
}

/// Rename a file or folder in place.
pub fn rename(path: &str, new_name: &str, overwrite: bool) -> Result<Outcome> {
    let from = resolve(path)?;
    if !from.exists() {
        bail!("{} does not exist", from.display());
    }
    let dest = renamed(&from, new_name)?;
    // A change of case only ("report.txt" -> "Report.txt") is the same file, not an overwrite.
    if dest.exists() && !same_path(&from, &dest) && !overwrite {
        bail!("{} already exists; Foxy won't replace it without asking", dest.display());
    }
    shell_op(FO_RENAME, &from, Some(&dest), QUIET)?;
    let listed = std::fs::read_dir(dest.parent().unwrap_or(&dest))?
        .flatten()
        .any(|e| e.file_name().to_string_lossy() == new_name.trim());
    if !listed {
        bail!("the rename did not take effect");
    }
    Ok(Outcome::new(format!("renamed {} to {}", from.display(), new_name.trim()), format!("{} exists", describe(&dest))))
}

/// Create a folder (and any missing parents).
pub fn create_folder(path: &str) -> Result<Outcome> {
    let dir = resolve(path)?;
    if dir.is_dir() {
        return Ok(Outcome::new(format!("{} already exists", dir.display()), "it is a folder".into()));
    }
    std::fs::create_dir_all(&dir)?;
    if !dir.is_dir() {
        bail!("{} was not created", dir.display());
    }
    Ok(Outcome::new(format!("created the folder {}", dir.display()), format!("{} exists", describe(&dir))))
}

/// Why `path` must not be deleted by Foxy at all, if so: drive roots, known folders, Windows and program folders,
/// and anything not on a local fixed disk (no Recycle Bin there: the delete would be permanent).
fn undeletable(path: &Path) -> Option<String> {
    if path.parent().is_none() {
        return Some("a drive root".into());
    }
    let lower = fold(&path.to_string_lossy());
    let windir = fold(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
    if lower.starts_with(&windir) || lower.contains(r"\program files") || lower.contains(r"\programdata") {
        return Some("a Windows or program folder".into());
    }
    let known = KNOWN.iter().filter_map(|(names, _)| known_folder(names[0]));
    if known.into_iter().any(|k| same_path(&k, path)) {
        return Some("one of your main folders".into());
    }
    let root: PathBuf = path.components().take(2).collect();
    // SAFETY: reads the drive type of a root path.
    let kind = unsafe { GetDriveTypeW(&HSTRING::from(root.as_os_str())) };
    if kind != DRIVE_FIXED {
        return Some("not on a local disk, so it could not go to the Recycle Bin".into());
    }
    None
}

/// Move a file or folder to the Recycle Bin. Never deletes permanently.
pub fn delete(path: &str) -> Result<Outcome> {
    let p = resolve(path)?;
    if !p.exists() {
        bail!("{} does not exist", p.display());
    }
    if let Some(why) = undeletable(&p) {
        bail!("Foxy won't delete {}: {why}", p.display());
    }
    shell_op(FO_DELETE, &p, None, RECYCLE)?;
    if p.exists() {
        bail!("{} is still there", p.display());
    }
    Ok(Outcome::new(format!("moved {} to the Recycle Bin", p.display()), format!("{} is gone from its folder", p.display())))
}

/// "512 B", "12 KB", "3.4 MB".
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut x = bytes as f64 / 1024.0;
    let mut unit = 0;
    while x >= 1024.0 && unit < UNITS.len() - 1 {
        x /= 1024.0;
        unit += 1;
    }
    if x < 10.0 { format!("{x:.1} {}", UNITS[unit]) } else { format!("{x:.0} {}", UNITS[unit]) }
}

/// "2026-12-17" from seconds since 1970 (UTC; civil-from-days).
fn date(secs: u64) -> String {
    let days = (secs / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The folder's visible content: folders first, then files with size and date. Hidden and system items are left
/// out, like Explorer does by default.
pub fn list(folder: &str, max: usize) -> Result<Outcome> {
    let dir = resolve(folder)?;
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let mut items: Vec<(bool, String, u64, u64)> = std::fs::read_dir(&dir)?
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            if m.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
                return None;
            }
            let modified = m.modified().ok()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            Some((m.is_dir(), e.file_name().to_string_lossy().to_string(), m.len(), modified))
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    let folders = items.iter().filter(|i| i.0).count();
    let mut out = format!("{} ({folders} folders, {} files)", dir.display(), items.len() - folders);
    for (is_dir, name, len, modified) in items.iter().take(max) {
        if *is_dir {
            out.push_str(&format!("\n[folder] {name}"));
        } else {
            out.push_str(&format!("\n{name}  {}  {}", size(*len), date(*modified)));
        }
    }
    if items.len() > max {
        out.push_str(&format!("\n… {} more", items.len() - max));
    }
    Ok(Outcome::new(out, "read from disk just now".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("foxy-apps-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().to_string()
    }

    #[test]
    fn known_folders_resolve_in_english_and_french() {
        let desktop = known_folder("Desktop").expect("desktop");
        assert!(desktop.is_absolute());
        assert_eq!(known_folder("Bureau"), Some(desktop.clone()));
        assert_eq!(known_folder("Téléchargements"), known_folder("downloads"));
        assert_eq!(resolve("Bureau\\notes\\a.txt").unwrap(), desktop.join("notes\\a.txt"));
        assert_eq!(resolve("desktop/a.txt").unwrap(), desktop.join("a.txt"));
        assert_eq!(resolve("\"Bureau\"").unwrap(), desktop);
        assert!(resolve("some\\relative.txt").unwrap_err().to_string().contains("known folder"));
        assert_eq!(resolve(r"C:\x\y.txt").unwrap(), PathBuf::from(r"C:\x\y.txt"));
        // A localized name under the profile maps to the real folder when it doesn't exist as written.
        let profile = known_folder("profile").unwrap();
        let fr = profile.join("Téléchargements").join("r.pdf");
        if !fr.exists() {
            assert_eq!(resolve(&s(&fr)).unwrap(), known_folder("Downloads").unwrap().join("r.pdf"));
        }
    }

    #[test]
    fn expands_variables() {
        let temp = std::env::var("TEMP").unwrap();
        assert_eq!(expand_vars("%TEMP%\\a"), format!("{temp}\\a"));
        assert_eq!(expand_vars("%FOXY_NO_SUCH_VAR%\\a"), "%FOXY_NO_SUCH_VAR%\\a");
        assert_eq!(expand_vars("100%"), "100%");
    }

    #[test]
    fn formats_sizes_and_dates() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(12 * 1024), "12 KB");
        assert_eq!(size(3_500_000), "3.3 MB");
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_798_675_200), "2026-12-31");
        assert_eq!(multi_sz(Path::new("ab")), vec![97, 98, 0, 0]);
    }

    #[test]
    fn file_round_trip_in_a_temp_folder() {
        let dir = temp_dir("files");
        let a = dir.join("a.txt");
        std::fs::write(&a, "hello fox").unwrap();

        let made = create_folder(&s(&dir.join("sub\\deeper"))).unwrap();
        assert!(made.check.contains("folder"), "{}", made.check);

        let listed = list(&s(&dir), LIST_MAX).unwrap().summary;
        assert!(listed.contains("(1 folders, 1 files)") && listed.contains("[folder] sub") && listed.contains("a.txt  9 B"), "{listed}");

        copy(&s(&a), &s(&dir.join("sub")), false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("sub\\a.txt")).unwrap(), "hello fox");
        // Never replaced without permission; replaced with it.
        assert!(would_overwrite(&s(&a), &s(&dir.join("sub"))));
        let refused = copy(&s(&a), &s(&dir.join("sub")), false).unwrap_err().to_string();
        assert!(refused.contains("already exists"), "{refused}");
        std::fs::write(&a, "newer").unwrap();
        copy(&s(&a), &s(&dir.join("sub")), true).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("sub\\a.txt")).unwrap(), "newer");

        let renamed = rename(&s(&a), "b.txt", false).unwrap();
        assert!(renamed.check.contains("b.txt"));
        assert!(!a.exists() && dir.join("b.txt").exists());
        assert!(rename(&s(&dir.join("b.txt")), "bad/name.txt", false).is_err());
        rename(&s(&dir.join("b.txt")), "B.txt", false).expect("a change of case is not an overwrite");

        let moved = move_to(&s(&dir.join("B.txt")), &s(&dir.join("sub\\deeper")), false).unwrap();
        assert!(moved.check.contains("original is gone"), "{}", moved.check);
        assert!(dir.join("sub\\deeper\\B.txt").exists());
        assert!(move_to(&s(&dir.join("sub")), &s(&dir.join("sub\\deeper")), false).is_err(), "not into itself");

        // The real delete puts the file in the user's Recycle Bin, so it runs only when asked:
        // set FOXY_TEST_RECYCLE=1.
        if std::env::var("FOXY_TEST_RECYCLE").is_ok_and(|v| v == "1") {
            let gone = delete(&s(&dir.join("sub\\deeper\\B.txt"))).unwrap();
            assert!(gone.summary.contains("Recycle Bin"));
            assert!(!dir.join("sub\\deeper\\B.txt").exists());
        }
        assert!(delete(&s(&dir.join("nothing.txt"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_to_delete_roots_and_main_folders() {
        assert!(undeletable(Path::new(r"C:\")).is_some());
        assert!(undeletable(&known_folder("Desktop").unwrap()).is_some());
        assert!(undeletable(&known_folder("profile").unwrap()).is_some());
        assert!(undeletable(Path::new(r"C:\Windows\System32\drivers")).is_some());
        assert!(undeletable(Path::new(r"C:\Program Files\App")).is_some());
        assert!(undeletable(&std::env::temp_dir().join("x.txt")).is_none());
    }
}
