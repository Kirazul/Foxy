//! The app tools as model tool specs (same JSON-schema format as foxy-brain's), a preflight that gathers the facts
//! the guard needs, and the dispatcher that runs a call.
//!
//! Flow for one call: [`preflight`] (reads only) → the guard decides from its facts → [`call`] with a [`Permit`]
//! saying whether replacing existing data was approved.

use anyhow::{Result, anyhow, bail};
use foxy_core::Risk;
use serde_json::{Value as Json, json};

use crate::com::{App, EXCEL, OUTLOOK, Office, POWERPOINT, Start, WORD, installed};
use crate::{Outcome, excel, files, outlook, powerpoint, word};

/// One tool: its name, the app it needs (None: always available), its risk hint and its JSON schema.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    /// The Office app (ProgID) the tool needs.
    pub progid: Option<&'static str>,
    /// read = Safe, write = Notice, delete = Approve. A hint only: the guard decides (see [`Preflight`]).
    pub risk: Risk,
    /// `{"type": "function", "function": {name, description, parameters}}`.
    pub schema: Json,
}

fn spec(office: Option<Office>, risk: Risk, name: &'static str, description: &str, properties: Json, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name,
        progid: office.map(|o| o.progid),
        risk,
        schema: json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": { "type": "object", "properties": properties, "required": required },
            }
        }),
    }
}

const WORKBOOK: &str = "open workbook name (\"Budget.xlsx\") or file path; default: the active workbook";
const DOCUMENT: &str = "open document name or file path; default: the active document";

/// Every app tool.
pub fn describe() -> Vec<ToolSpec> {
    let (safe, notice, approve) = (Risk::Safe, Risk::Notice, Risk::Approve);
    let (xl, wd, ol, pp) = (Some(EXCEL), Some(WORD), Some(OUTLOOK), Some(POWERPOINT));
    vec![
        spec(xl, safe, "excel_workbook", "Excel: open a workbook file (macros stay off) or describe the active one: \
            its sheets and used range. Use the excel_* tools instead of clicking cells: exact and fast.", json!({
            "path": { "type": "string", "description": "file to open; omit for the active workbook" }
        }), &[]),
        spec(xl, safe, "excel_read", "Excel: read a range as a table of values (the sheet's used range if no range).", json!({
            "workbook": { "type": "string", "description": WORKBOOK },
            "sheet": { "type": "string" },
            "range": { "type": "string", "description": "e.g. \"A1:D20\" or \"Sheet2!B2:C9\"" }
        }), &[]),
        spec(xl, notice, "excel_write", "Excel: write values and formulas into cells, starting at one cell and going \
            right and down; read back after. Formulas in English with commas, e.g. \"=SUM(B2:B9)\". Opens Excel \
            and a new workbook if none is open.", json!({
            "workbook": { "type": "string", "description": WORKBOOK },
            "sheet": { "type": "string" },
            "start": { "type": "string", "description": "top-left cell, e.g. \"A1\"" },
            "values": { "type": "array", "description": "rows of cells, e.g. [[\"Name\",\"Age\"],[\"Ann\",31]]; null clears a cell",
                "items": { "type": "array", "items": {} } }
        }), &["start", "values"]),
        spec(xl, notice, "excel_add_sheet", "Excel: add a sheet at the end with this name.", json!({
            "workbook": { "type": "string", "description": WORKBOOK },
            "name": { "type": "string" }
        }), &["name"]),
        spec(xl, notice, "excel_save", "Excel: save the workbook, or save it as a new file (.xlsx, .xlsm, .xls, .csv).", json!({
            "workbook": { "type": "string", "description": WORKBOOK },
            "path": { "type": "string", "description": "full path to save as; omit to save in place" }
        }), &[]),
        spec(wd, safe, "word_read", "Word: read the document's text.", json!({
            "document": { "type": "string", "description": DOCUMENT },
            "max_chars": { "type": "integer", "description": "default 4000" }
        }), &[]),
        spec(wd, notice, "word_insert", "Word: insert text at the cursor or at the end of the document (\\n starts a \
            paragraph); read back after. Opens Word and a new document if none is open.", json!({
            "document": { "type": "string", "description": DOCUMENT },
            "text": { "type": "string" },
            "at": { "type": "string", "enum": ["cursor", "end"], "description": "default cursor" }
        }), &["text"]),
        spec(wd, notice, "word_replace", "Word: replace every occurrence of a text in the whole document.", json!({
            "document": { "type": "string", "description": DOCUMENT },
            "find": { "type": "string" },
            "replace": { "type": "string" },
            "match_case": { "type": "boolean" }
        }), &["find", "replace"]),
        spec(wd, notice, "word_save", "Word: save the document, or save it as a new file (.docx, .pdf, .txt, .rtf, .odt).", json!({
            "document": { "type": "string", "description": DOCUMENT },
            "path": { "type": "string", "description": "full path to save as; omit to save in place" }
        }), &[]),
        spec(ol, notice, "outlook_draft", "Outlook: write an email as a DRAFT and open it on screen. It is never \
            sent by this tool: to send, click Send in the draft window (Foxy asks the user first).", json!({
            "to": { "type": "string", "description": "addresses separated by ;" },
            "cc": { "type": "string" },
            "subject": { "type": "string" },
            "body": { "type": "string" },
            "attachments": { "type": "array", "items": { "type": "string" }, "description": "file paths" }
        }), &["to", "subject", "body"]),
        spec(ol, safe, "outlook_inbox", "Outlook: list the newest inbox messages (subject, sender, date, unread).", json!({
            "count": { "type": "integer", "description": "default 10, max 50" }
        }), &[]),
        spec(pp, notice, "powerpoint_add_slide", "PowerPoint: add a slide with a title and a body (each line a bullet) \
            at the end of the open presentation (a new one if none).", json!({
            "title": { "type": "string" },
            "body": { "type": "string" }
        }), &["title"]),
        spec(None, safe, "files_list", "List a folder: subfolders, then files with size and date. Paths may start \
            with Desktop, Documents, Downloads, Pictures, Music, Videos (or their French names).", json!({
            "folder": { "type": "string", "description": "e.g. \"Downloads\" or \"C:\\\\Projects\"" }
        }), &["folder"]),
        spec(None, notice, "files_create_folder", "Create a folder (and missing parents).", json!({
            "path": { "type": "string" }
        }), &["path"]),
        spec(None, notice, "files_copy", "Copy a file or folder; into `to` when it is a folder. Never replaces \
            an existing item without asking the user.", json!({
            "from": { "type": "string" }, "to": { "type": "string" }
        }), &["from", "to"]),
        spec(None, notice, "files_move", "Move a file or folder; into `to` when it is a folder. Never replaces \
            an existing item without asking the user.", json!({
            "from": { "type": "string" }, "to": { "type": "string" }
        }), &["from", "to"]),
        spec(None, notice, "files_rename", "Rename a file or folder in place.", json!({
            "path": { "type": "string" }, "new_name": { "type": "string", "description": "name only, e.g. \"report-2026.pdf\"" }
        }), &["path", "new_name"]),
        spec(None, approve, "files_delete", "Move a file or folder to the Recycle Bin (never a permanent delete). \
            The user is asked first.", json!({
            "path": { "type": "string" }
        }), &["path"]),
    ]
}

/// The tools whose app is installed on this PC (file tools always are).
pub fn describe_available() -> Vec<ToolSpec> {
    describe().into_iter().filter(|t| t.progid.is_none_or(installed)).collect()
}

/// True when `name` is one of these tools.
pub fn is_app_tool(name: &str) -> bool {
    describe().iter().any(|t| t.name == name)
}

/// What the guard needs to know about one call, gathered without changing anything.
#[derive(Clone, Debug, PartialEq)]
pub struct Preflight {
    /// The tool's risk hint.
    pub hint: Risk,
    /// Files and folders the call creates, changes or removes (full paths).
    pub paths: Vec<String>,
    /// Text it writes that could act by itself: Excel cell values and formulas.
    pub content: String,
    /// It would replace existing data: a file, or non-empty cells.
    pub overwrites: bool,
    /// One line for the approval card, e.g. "move C:\a.txt to C:\b\a.txt".
    pub action: String,
}

/// Exactly what the guard allowed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permit {
    /// Replacing existing files or non-empty cells was approved.
    pub overwrite: bool,
}

fn arg<'a>(args: &'a Json, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn need<'a>(args: &'a Json, key: &str) -> Result<&'a str> {
    arg(args, key).ok_or_else(|| anyhow!("missing \"{key}\""))
}

/// A workbook or document argument: an open file's name stays a name, anything path-like becomes a full path.
fn doc_arg(args: &Json, key: &str) -> Result<Option<String>> {
    match arg(args, key) {
        Some(v) if v.contains(['\\', '/', '%', '~']) => Ok(Some(files::resolve(v)?.to_string_lossy().into())),
        Some(v) => Ok(Some(v.to_string())),
        None => Ok(None),
    }
}

fn path_arg(args: &Json, key: &str) -> Result<Option<String>> {
    arg(args, key).map(|v| files::resolve(v).map(|p| p.to_string_lossy().to_string())).transpose()
}

fn full(path: &str) -> Result<String> {
    Ok(files::resolve(path)?.to_string_lossy().into())
}

fn hint(name: &str) -> Result<Risk> {
    describe().into_iter().find(|t| t.name == name).map(|t| t.risk).ok_or_else(|| anyhow!("unknown app tool {name}"))
}

/// Gather the facts about a call for the guard. Only reads (paths, existing files, target cells).
pub fn preflight(name: &str, args: &Json) -> Result<Preflight> {
    let mut p = Preflight { hint: hint(name)?, paths: Vec::new(), content: String::new(), overwrites: false, action: String::new() };
    match name {
        "files_copy" | "files_move" => {
            let (from, to) = (full(need(args, "from")?)?, full(need(args, "to")?)?);
            let dest = files::destination(from.as_ref(), to.as_ref()).to_string_lossy().to_string();
            p.overwrites = files::would_overwrite(&from, &to);
            p.action = format!("{} {from} to {dest}", if name == "files_copy" { "copy" } else { "move" });
            if name == "files_move" {
                p.paths.push(from);
            }
            p.paths.push(dest);
        }
        "files_rename" => {
            let from = files::resolve(need(args, "path")?)?;
            let dest = files::renamed(&from, need(args, "new_name")?)?;
            p.overwrites = dest.exists() && !from.to_string_lossy().eq_ignore_ascii_case(&dest.to_string_lossy());
            p.action = format!("rename {} to {}", from.display(), dest.display());
            p.paths = vec![from.to_string_lossy().into(), dest.to_string_lossy().into()];
        }
        "files_delete" => {
            let path = full(need(args, "path")?)?;
            p.action = format!("move {path} to the Recycle Bin");
            p.paths.push(path);
        }
        "files_create_folder" => {
            let path = full(need(args, "path")?)?;
            p.action = format!("create the folder {path}");
            p.paths.push(path);
        }
        "files_list" => p.action = format!("list {}", full(need(args, "folder")?)?),
        "excel_write" => {
            let values = excel::inputs_from_json(args.get("values").ok_or_else(|| anyhow!("missing \"values\""))?)?;
            let start = need(args, "start")?;
            p.content = values
                .iter()
                .flatten()
                .filter_map(|v| if let excel::Input::Text(t) = v { Some(t.as_str()) } else { None })
                .collect::<Vec<_>>()
                .join("\n");
            // Excel not open yet means a new workbook: nothing to overwrite.
            if let Ok(app) = excel::connect(Start::Never) {
                let book = doc_arg(args, "workbook")?;
                p.overwrites = excel::occupied(&app, book.as_deref(), arg(args, "sheet"), start, &values).unwrap_or(0) > 0;
            }
            let cols = values.iter().map(Vec::len).max().unwrap_or(0);
            p.action = format!("write {}×{cols} cells in Excel from {start}", values.len());
        }
        "excel_save" | "word_save" => {
            if let Some(path) = path_arg(args, "path")? {
                p.overwrites = std::path::Path::new(&path).exists();
                p.action = format!("save as {path}");
                p.paths.push(path);
            } else {
                p.action = "save in place".into();
            }
        }
        "excel_workbook" => {
            if let Some(path) = path_arg(args, "path")? {
                p.hint = Risk::Notice;
                p.action = format!("open {path} in Excel");
            }
        }
        "outlook_draft" => p.action = format!("write a draft to {} (not sent)", arg(args, "to").unwrap_or("?")),
        other => p.action = other.replace('_', " "),
    }
    Ok(p)
}

/// Run one app tool. `permit` carries what the guard allowed; without `overwrite` nothing existing is replaced.
pub fn call(name: &str, args: &Json, permit: Permit) -> Result<Outcome> {
    let a = args;
    let ow = permit.overwrite;
    match name {
        "excel_workbook" => {
            let path = path_arg(a, "path")?;
            let start = if path.is_some() { Start::Visible } else { Start::Never };
            excel::workbook_info(&excel::connect(start)?, path.as_deref())
        }
        "excel_read" => {
            let table = excel::read_range(&excel::connect(Start::Never)?, doc_arg(a, "workbook")?.as_deref(), arg(a, "sheet"), arg(a, "range"))?;
            Ok(Outcome::new(table.to_text(), "read from Excel just now".into()))
        }
        "excel_write" => {
            let values = excel::inputs_from_json(a.get("values").ok_or_else(|| anyhow!("missing \"values\""))?)?;
            let app = excel::connect(Start::Visible)?;
            let (book, sheet, start) = (doc_arg(a, "workbook")?, arg(a, "sheet"), need(a, "start")?);
            if !ow && !app_is_new(&app) && excel::occupied(&app, book.as_deref(), sheet, start, &values).unwrap_or(0) > 0 {
                bail!("those cells are not empty; Foxy won't overwrite them without asking");
            }
            excel::write_range(&app, book.as_deref(), sheet, start, &values)
        }
        "excel_add_sheet" => excel::add_sheet(&excel::connect(Start::Visible)?, doc_arg(a, "workbook")?.as_deref(), need(a, "name")?),
        "excel_save" => excel::save(&excel::connect(Start::Never)?, doc_arg(a, "workbook")?.as_deref(), path_arg(a, "path")?.as_deref(), ow),
        "word_read" => {
            let max = a.get("max_chars").and_then(Json::as_u64).unwrap_or(4000).clamp(100, 50_000) as usize;
            word::read(&word::connect(Start::Never)?, doc_arg(a, "document")?.as_deref(), max)
        }
        "word_insert" => {
            let at = if arg(a, "at") == Some("end") { word::At::End } else { word::At::Cursor };
            word::insert(&word::connect(Start::Visible)?, doc_arg(a, "document")?.as_deref(), need(a, "text")?, at)
        }
        "word_replace" => {
            let replace = a.get("replace").and_then(Json::as_str).ok_or_else(|| anyhow!("missing \"replace\""))?;
            let case = a.get("match_case").and_then(Json::as_bool).unwrap_or(false);
            word::replace(&word::connect(Start::Never)?, doc_arg(a, "document")?.as_deref(), need(a, "find")?, replace, case)
        }
        "word_save" => word::save(&word::connect(Start::Never)?, doc_arg(a, "document")?.as_deref(), path_arg(a, "path")?.as_deref(), ow),
        "outlook_draft" => {
            let attachments = a
                .get("attachments")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .map(full)
                .collect::<Result<Vec<_>>>()?;
            let text = |k: &str| a.get(k).and_then(Json::as_str).unwrap_or_default().to_string();
            let d = outlook::Draft { to: text("to"), cc: text("cc"), subject: text("subject"), body: text("body"), attachments };
            outlook::draft(&outlook::connect(Start::Visible)?, &d)
        }
        "outlook_inbox" => {
            let count = a.get("count").and_then(Json::as_u64).unwrap_or(10) as usize;
            outlook::inbox(&outlook::connect(Start::Visible)?, count)
        }
        "powerpoint_add_slide" => powerpoint::add_slide(
            &powerpoint::connect(Start::Visible)?,
            arg(a, "title").unwrap_or_default(),
            a.get("body").and_then(Json::as_str).unwrap_or_default(),
        ),
        "files_list" => files::list(need(a, "folder")?, files::LIST_MAX),
        "files_create_folder" => files::create_folder(need(a, "path")?),
        "files_copy" => files::copy(need(a, "from")?, need(a, "to")?, ow),
        "files_move" => files::move_to(need(a, "from")?, need(a, "to")?, ow),
        "files_rename" => files::rename(need(a, "path")?, need(a, "new_name")?, ow),
        "files_delete" => files::delete(need(a, "path")?),
        other => bail!("unknown app tool {other}"),
    }
}

/// An instance Foxy just started holds no user data yet.
fn app_is_new(app: &App) -> bool {
    app.started
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("foxy-apps-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn specs_are_well_formed_and_unique() {
        let specs = describe();
        let mut names: Vec<&str> = specs.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), specs.len(), "names are unique");
        for t in &specs {
            assert_eq!(t.schema["function"]["name"], t.name);
            assert_eq!(t.schema["function"]["parameters"]["type"], "object");
            let required = t.schema["function"]["parameters"]["required"].as_array().unwrap();
            for r in required {
                assert!(t.schema["function"]["parameters"]["properties"].get(r.as_str().unwrap()).is_some(), "{}: {r}", t.name);
            }
            // Reads are safe, everything that changes something is at least a notice.
            let reads = ["excel_workbook", "excel_read", "word_read", "outlook_inbox", "files_list"];
            assert_eq!(t.risk == Risk::Safe, reads.contains(&t.name), "{}", t.name);
        }
        assert_eq!(hint("files_delete").unwrap(), Risk::Approve);
        assert!(is_app_tool("excel_write") && !is_app_tool("click"));
        // File tools need no app; Office tools are listed only when installed.
        let available = describe_available();
        assert!(available.iter().any(|t| t.name == "files_list"));
        assert_eq!(available.iter().any(|t| t.name == "excel_read"), installed("Excel.Application"));
    }

    #[test]
    fn preflight_reports_overwrites_and_paths() {
        let dir = temp_dir("preflight");
        let (a, sub) = (dir.join("a.txt"), dir.join("sub"));
        std::fs::write(&a, "x").unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().to_string();

        let copy = preflight("files_copy", &json!({ "from": s(&a), "to": s(&sub) })).unwrap();
        assert!(!copy.overwrites);
        assert_eq!(copy.paths, vec![s(&sub.join("a.txt"))]);
        std::fs::write(sub.join("a.txt"), "y").unwrap();
        let mv = preflight("files_move", &json!({ "from": s(&a), "to": s(&sub) })).unwrap();
        assert!(mv.overwrites && mv.paths.len() == 2 && mv.action.starts_with("move "));

        let del = preflight("files_delete", &json!({ "path": s(&a) })).unwrap();
        assert_eq!((del.hint, del.paths.clone()), (Risk::Approve, vec![s(&a)]));
        assert!(preflight("files_delete", &json!({})).is_err());
        assert!(preflight("nope", &json!({})).is_err());

        let save = preflight("word_save", &json!({ "path": s(&a) })).unwrap();
        assert!(save.overwrites);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn calls_refuse_to_overwrite_without_a_permit() {
        let dir = temp_dir("permit");
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&a, "new").unwrap();
        std::fs::write(&b, "old").unwrap();
        let args = json!({ "from": a.to_string_lossy(), "to": b.to_string_lossy() });
        assert!(call("files_copy", &args, Permit::default()).is_err());
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "old");
        let out = call("files_copy", &args, Permit { overwrite: true }).unwrap();
        assert!(out.to_text().contains("verification: "));
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "new");
        let listed = call("files_list", &json!({ "folder": dir.to_string_lossy() }), Permit::default()).unwrap();
        assert!(listed.summary.contains("b.txt"));
        assert!(call("excel_frobnicate", &json!({}), Permit::default()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
