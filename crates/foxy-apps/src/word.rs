//! Word through its object model: read the document, insert text at the cursor or the end, find and replace,
//! save. Works on the user's running Word (or a new visible one); every change is read back.

use std::path::Path;

use anyhow::{Result, bail};

use crate::Outcome;
use crate::com::{App, Dispatch, Start, Var, WORD};

/// Word's find box takes at most 255 characters.
const FIND_MAX: usize = 255;
/// msoAutomationSecurityForceDisable: documents opened by Foxy never run their macros.
const MACROS_OFF: i32 = 3;
/// wdCollapseEnd.
const COLLAPSE_END: i32 = 0;
/// wdReplaceAll, wdFindStop.
const REPLACE_ALL: i32 = 2;
const FIND_STOP: i32 = 0;
/// wdAlertsNone.
const ALERTS_NONE: i32 = 0;

/// The user's Word, or (with [`Start::Visible`]) a new visible one.
pub fn connect(start: Start) -> Result<App> {
    App::connect(WORD, start)
}

/// Where to insert text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// At the text cursor (after the selection, which is kept).
    Cursor,
    /// At the end of the document.
    End,
}

/// Word separates paragraphs with "\r"; models and users write "\n".
fn to_word(text: &str) -> String {
    text.replace("\r\n", "\r").replace('\n', "\r")
}

fn from_word(text: &str) -> String {
    text.replace('\r', "\n").replace(['\u{7}', '\u{b}'], "\n")
}

fn same_file(a: &str, b: &str) -> bool {
    a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

/// A document by name or full path among the open ones (opening the path, macros off, if needed); the active
/// document when `which` is None. With `create`, a new document is added when none is open.
fn document(app: &App, which: Option<&str>, create: bool) -> Result<Dispatch> {
    let docs = app.obj.obj("Documents")?;
    match which.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => {
            for i in 1..=docs.count()? {
                let doc = docs.item(i)?;
                if same_file(&doc.text("Name")?, w) || same_file(&doc.text("FullName")?, w) {
                    return Ok(doc);
                }
            }
            if !Path::new(w).is_absolute() {
                bail!("no open document is called {w}");
            }
            if !Path::new(w).exists() {
                bail!("{w} does not exist");
            }
            let before = app.obj.get("AutomationSecurity").ok();
            let _ = app.obj.put("AutomationSecurity", Var::int(MACROS_OFF));
            let opened = docs.obj_with("Open", vec![Var::str(w)]);
            if let Some(before) = before {
                let _ = app.obj.put("AutomationSecurity", before);
            }
            opened
        }
        None if docs.count()? > 0 => app.obj.obj("ActiveDocument"),
        None if create => docs.obj_with("Add", Vec::new()),
        None => bail!("no document is open in Word"),
    }
}

fn all_text(doc: &Dispatch) -> Result<String> {
    Ok(from_word(&doc.obj("Content")?.text("Text")?))
}

/// Text between two character positions.
fn span(doc: &Dispatch, start: i64, end: i64) -> Result<String> {
    doc.obj_with("Range", vec![Var::int(start as i32), Var::int(end as i32)])?.text("Text")
}

fn position(obj: &Dispatch, name: &str) -> Result<i64> {
    Ok(obj.get(name)?.number().unwrap_or(0.0) as i64)
}

/// The document's text, cut to `max_chars`.
pub fn read(app: &App, which: Option<&str>, max_chars: usize) -> Result<Outcome> {
    let doc = document(app, which, false)?;
    let text = all_text(&doc)?;
    let total = text.chars().count();
    let shown: String = text.chars().take(max_chars).collect();
    let more = if total > max_chars { format!("\n… {} more characters", total - max_chars) } else { String::new() };
    Ok(Outcome::new(
        format!("{} ({total} characters):\n{}{more}", doc.text("Name")?, shown.trim_end()),
        "read from Word just now".into(),
    ))
}

/// Insert text at the cursor or at the end, then read the inserted span back.
pub fn insert(app: &App, which: Option<&str>, text: &str, at: At) -> Result<Outcome> {
    if text.is_empty() {
        bail!("no text to insert");
    }
    let doc = document(app, which, true)?;
    let word_text = to_word(text);
    let len = word_text.encode_utf16().count() as i64;
    let start = match at {
        At::End => {
            let content = doc.obj("Content")?;
            // The last paragraph mark stays last: text goes just before it.
            let end = position(&content, "End")?.saturating_sub(1).max(0);
            doc.obj_with("Range", vec![Var::int(end as i32), Var::int(end as i32)])?.call("InsertAfter", vec![Var::str(&word_text)])?;
            end
        }
        At::Cursor => {
            let selection = doc.obj("ActiveWindow")?.obj("Selection")?;
            if position(&selection, "Start")? != position(&selection, "End")? {
                selection.call("Collapse", vec![Var::int(COLLAPSE_END)])?;
            }
            let start = position(&selection, "Start")?;
            selection.call("InsertAfter", vec![Var::str(&word_text)])?;
            // Leave the cursor after the new text, as typing would.
            selection.call("Collapse", vec![Var::int(COLLAPSE_END)])?;
            start
        }
    };
    let back = span(&doc, start, start + len)?;
    if back != word_text {
        bail!("Word shows \"{}\" where the text was inserted", from_word(&back));
    }
    let place = if at == At::End { "at the end" } else { "at the cursor" };
    Ok(Outcome::new(
        format!("inserted {} characters {place} of {}", text.chars().count(), doc.text("Name")?),
        format!("read back the inserted text at position {start}: it matches"),
    ))
}

/// Occurrences of `needle` in `hay` (case-insensitive unless `match_case`).
fn occurrences(hay: &str, needle: &str, match_case: bool) -> usize {
    if needle.is_empty() {
        return 0;
    }
    if match_case { hay.matches(needle).count() } else { hay.to_lowercase().matches(&needle.to_lowercase()).count() }
}

/// Replace every occurrence of `find` with `replace` in the whole document.
pub fn replace(app: &App, which: Option<&str>, find: &str, replace: &str, match_case: bool) -> Result<Outcome> {
    if find.is_empty() || find.chars().count() > FIND_MAX || replace.chars().count() > FIND_MAX {
        bail!("find and replace texts must be 1 to {FIND_MAX} characters");
    }
    let doc = document(app, which, false)?;
    let before = occurrences(&all_text(&doc)?, find, match_case);
    if before == 0 {
        return Ok(Outcome::new(format!("\"{find}\" is not in {}", doc.text("Name")?), "nothing was changed".into()));
    }
    let finder = doc.obj("Content")?.obj("Find")?;
    let _ = finder.call("ClearFormatting", Vec::new());
    let _ = finder.obj("Replacement").and_then(|r| r.call("ClearFormatting", Vec::new()));
    // Execute(FindText, MatchCase, MatchWholeWord, MatchWildcards, MatchSoundsLike, MatchAllWordForms, Forward,
    //         Wrap, Format, ReplaceWith, Replace)
    finder.call(
        "Execute",
        vec![
            Var::str(&to_word(find)),
            Var::bool(match_case),
            Var::bool(false),
            Var::bool(false),
            Var::bool(false),
            Var::bool(false),
            Var::bool(true),
            Var::int(FIND_STOP),
            Var::bool(false),
            Var::str(&to_word(replace)),
            Var::int(REPLACE_ALL),
        ],
    )?;
    let text = all_text(&doc)?;
    let left = occurrences(&text, find, match_case);
    let now = occurrences(&text, replace, match_case);
    // Replacing "cat" with "cats" leaves "cat" inside every "cats": only count what is not part of the new text.
    let leftover = if !replace.is_empty() && occurrences(replace, find, match_case) > 0 { 0 } else { left };
    if leftover > 0 {
        bail!("{leftover} of {before} \"{find}\" are still in the document");
    }
    Ok(Outcome::new(
        format!("replaced {before} × \"{find}\" with \"{replace}\" in {}", doc.text("Name")?),
        format!("re-read the document: \"{find}\" is gone, \"{replace}\" occurs {now} times"),
    ))
}

/// Word's file format number for a file extension.
fn file_format(path: &str) -> Option<i32> {
    let ext = Path::new(path).extension()?.to_string_lossy().to_lowercase();
    Some(match ext.as_str() {
        "docx" => 16,
        "docm" => 13,
        "doc" => 0,
        "rtf" => 6,
        "txt" => 2,
        "pdf" => 17,
        "odt" => 23,
        _ => return None,
    })
}

/// Save the document, or save it as `path`. An existing file is only replaced with `overwrite`.
pub fn save(app: &App, which: Option<&str>, path: Option<&str>, overwrite: bool) -> Result<Outcome> {
    let doc = document(app, which, false)?;
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        None => {
            if doc.text("Path")?.is_empty() {
                bail!("this document was never saved: give a path to save it as");
            }
            doc.call("Save", Vec::new())?;
        }
        Some(p) => {
            if !Path::new(p).is_absolute() {
                bail!("give a full path to save as");
            }
            let exists = Path::new(p).exists();
            if exists && !overwrite {
                bail!("{p} already exists; Foxy won't replace it without asking");
            }
            let format = file_format(p).map_or_else(Var::missing, Var::int);
            let alerts = app.obj.get("DisplayAlerts").ok();
            if exists {
                app.obj.put("DisplayAlerts", Var::int(ALERTS_NONE))?;
            }
            let saved = doc.call("SaveAs2", vec![Var::str(p), format]);
            if let Some(alerts) = alerts.filter(|_| exists) {
                let _ = app.obj.put("DisplayAlerts", alerts);
            }
            saved?;
        }
    }
    let full = doc.text("FullName")?;
    match std::fs::metadata(&full) {
        Ok(m) if doc.get("Saved")?.truthy() => {
            Ok(Outcome::new(format!("saved {full}"), format!("the file exists ({} bytes) and Word shows no unsaved changes", m.len())))
        }
        _ => bail!("Word did not confirm the save of {full}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_conversions_and_counting() {
        assert_eq!(to_word("a\nb\r\nc"), "a\rb\rc");
        assert_eq!(from_word("a\rb\u{7}"), "a\nb\n");
        assert_eq!(occurrences("Fox fox FOX", "fox", false), 3);
        assert_eq!(occurrences("Fox fox FOX", "fox", true), 1);
        assert_eq!(occurrences("abc", "", false), 0);
        assert_eq!(file_format(r"C:\x\r.PDF"), Some(17));
    }

    /// Runs only where Word is installed and not already open (so the user's documents are never touched).
    #[test]
    fn word_round_trip_in_a_private_instance() {
        if !crate::com::installed(WORD.progid) || App::is_running(WORD) {
            eprintln!("Word is not installed or is in use: skipped");
            return;
        }
        let app = App::start_hidden(WORD).expect("start Word");
        let result = (|| -> Result<()> {
            let doc = app.obj.obj("Documents")?.obj_with("Add", Vec::new())?;
            let name = doc.text("Name")?;
            insert(&app, Some(&name), "Hello fox.\nThe fox runs.", At::End)?;
            insert(&app, Some(&name), "Intro. ", At::Cursor)?;
            assert!(read(&app, Some(&name), 500)?.summary.contains("The fox runs."));
            let replaced = replace(&app, Some(&name), "fox", "cat", false)?;
            assert!(replaced.summary.contains("replaced 2"), "{}", replaced.summary);
            let path = std::env::temp_dir().join(format!("foxy-apps-test-{}.docx", std::process::id()));
            let p = path.to_string_lossy().to_string();
            save(&app, Some(&name), Some(&p), false)?;
            assert!(save(&app, Some(&name), Some(&p), false).is_err(), "never replaced without permission");
            doc.call("Close", vec![Var::int(0)])?;
            let _ = std::fs::remove_file(&path);
            Ok(())
        })();
        let _ = app.obj.call("Quit", vec![Var::int(0)]);
        drop(app);
        result.unwrap();
    }
}
