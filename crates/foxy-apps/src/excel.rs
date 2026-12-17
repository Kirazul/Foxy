//! Excel through its object model: workbooks, ranges as tables, values and formulas, sheets, saving.
//!
//! Works on the user's running Excel (or a new visible one). Formulas are written in English with `,` separators
//! (`Range.Formula`), whatever the Windows language. Every write is read back from the sheet.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use serde_json::Value as Json;

use crate::Outcome;
use crate::com::{App, Dispatch, EXCEL, Start, Value, Var};

/// Most cells read at once; bigger ranges are cut to their top-left corner.
const MAX_ROWS: usize = 200;
const MAX_COLS: usize = 30;
/// msoAutomationSecurityForceDisable: workbooks opened by Foxy never run their macros.
const MACROS_OFF: i32 = 3;

/// The user's Excel, or (with [`Start::Visible`]) a new visible one.
pub fn connect(start: Start) -> Result<App> {
    App::connect(EXCEL, start)
}

/// A range read as rows of cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    /// "Feuil1!A1:C3".
    pub address: String,
    pub rows: Vec<Vec<Value>>,
    /// The range was larger and was cut to `rows`.
    pub cut: bool,
}

impl Table {
    /// One line per row, cells separated by " | ", prefixed with the row number.
    pub fn to_text(&self) -> String {
        let (rows, cols) = (self.rows.len(), self.rows.first().map_or(0, Vec::len));
        let mut out = format!("{} ({rows} rows × {cols} columns{})", self.address, if self.cut { ", cut" } else { "" });
        let first_row = first_row_number(&self.address);
        for (i, row) in self.rows.iter().enumerate() {
            let cells: Vec<String> = row.iter().map(ToString::to_string).collect();
            out.push_str(&format!("\n{}: {}", first_row + i, cells.join(" | ")));
        }
        out
    }
}

/// The first row number of "Sheet!B3:D9" (3); 1 when it can't be read.
fn first_row_number(address: &str) -> usize {
    let cell = address.rsplit('!').next().unwrap_or(address);
    let digits: String =
        cell.split(':').next().unwrap_or("").chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or(1)
}

/// "Sheet 1!A1:B2" -> (Some("Sheet 1"), "A1:B2"); quotes around the sheet name are removed.
pub fn split_sheet(range: &str) -> (Option<String>, String) {
    match range.rsplit_once('!') {
        Some((sheet, cells)) => (Some(sheet.trim().trim_matches('\'').to_string()), cells.trim().to_string()),
        None => (None, range.trim().to_string()),
    }
}

/// A value to write: text (a formula when it starts with "="), number, true/false, or empty (clears the cell).
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Empty,
    Bool(bool),
    Number(f64),
    Text(String),
}

impl Input {
    pub fn from_json(v: &Json) -> Input {
        match v {
            Json::Null => Input::Empty,
            Json::Bool(b) => Input::Bool(*b),
            Json::Number(n) => n.as_f64().map_or(Input::Empty, Input::Number),
            Json::String(s) => Input::Text(s.clone()),
            other => Input::Text(other.to_string()),
        }
    }

    fn var(&self) -> Var {
        match self {
            Input::Empty => Var::empty(),
            Input::Bool(b) => Var::bool(*b),
            Input::Number(x) => Var::num(*x),
            Input::Text(t) => Var::str(t),
        }
    }

    fn is_formula(&self) -> bool {
        matches!(self, Input::Text(t) if t.starts_with('='))
    }

    /// Does the cell now hold what was written? Formulas are judged by their result not being an error.
    fn matches(&self, got: &Value) -> bool {
        match (self, got) {
            (Input::Empty, v) => v.is_empty(),
            (i, Value::Error(_)) if i.is_formula() => false,
            (i, _) if i.is_formula() => true,
            (Input::Number(x), Value::Number(y)) => (x - y).abs() <= 1e-9 * x.abs().max(1.0),
            (Input::Bool(a), Value::Bool(b)) => a == b,
            (Input::Text(t), v) => *t == v.to_string() || t.trim().parse::<f64>().is_ok_and(|x| Some(x) == v_number(v)),
            _ => false,
        }
    }
}

fn v_number(v: &Value) -> Option<f64> {
    if let Value::Number(x) = v { Some(*x) } else { None }
}

/// Values from JSON rows (`[["Name", "Age"], ["Ann", 31]]`); a flat list is one row.
pub fn inputs_from_json(values: &Json) -> Result<Vec<Vec<Input>>> {
    let rows = values.as_array().ok_or_else(|| anyhow!("values must be a list of rows"))?;
    let grid: Vec<Vec<Input>> = if rows.iter().all(Json::is_array) {
        rows.iter().map(|r| r.as_array().into_iter().flatten().map(Input::from_json).collect()).collect()
    } else {
        vec![rows.iter().map(Input::from_json).collect()]
    };
    if grid.is_empty() || grid.iter().all(Vec::is_empty) {
        bail!("no values to write");
    }
    Ok(grid)
}

fn same_file(a: &str, b: &str) -> bool {
    a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

/// Open `path` with its macros disabled, restoring the app's macro setting afterwards.
fn open_file(app: &App, path: &str) -> Result<Dispatch> {
    if !Path::new(path).exists() {
        bail!("{path} does not exist");
    }
    let before = app.obj.get("AutomationSecurity").ok();
    let _ = app.obj.put("AutomationSecurity", Var::int(MACROS_OFF));
    let opened = app.obj.obj("Workbooks").and_then(|books| books.obj_with("Open", vec![Var::str(path)]));
    if let Some(before) = before {
        let _ = app.obj.put("AutomationSecurity", before);
    }
    opened
}

/// A workbook by name ("Budget.xlsx") or full path among the open ones, opening the path if needed (and
/// `open_files`); the active workbook when `which` is None. With `create`, a new workbook is added when none is open.
fn workbook(app: &App, which: Option<&str>, open_files: bool, create: bool) -> Result<Dispatch> {
    let books = app.obj.obj("Workbooks")?;
    match which.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => {
            for i in 1..=books.count()? {
                let book = books.item(i)?;
                if same_file(&book.text("Name")?, w) || same_file(&book.text("FullName")?, w) {
                    return Ok(book);
                }
            }
            if open_files && Path::new(w).is_absolute() {
                return open_file(app, w);
            }
            bail!("no open workbook is called {w}");
        }
        None if books.count()? > 0 => app.obj.obj("ActiveWorkbook"),
        None if create => books.obj_with("Add", Vec::new()),
        None => bail!("no workbook is open in Excel"),
    }
}

fn sheet(book: &Dispatch, name: Option<&str>) -> Result<Dispatch> {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => book.obj("Worksheets")?.obj_with("Item", vec![Var::str(n)]).map_err(|_| {
            let names = sheet_names(book).unwrap_or_default().join(", ");
            anyhow!("there is no sheet \"{n}\" (sheets: {names})")
        }),
        None => book.obj("ActiveSheet"),
    }
}

fn sheet_names(book: &Dispatch) -> Result<Vec<String>> {
    let sheets = book.obj("Worksheets")?;
    (1..=sheets.count()?).map(|i| sheets.item(i)?.text("Name")).collect()
}

/// "A1:C3" of a range (no $ signs).
fn address(range: &Dispatch) -> Result<String> {
    Ok(range.get_with("Address", vec![Var::bool(false), Var::bool(false)])?.text())
}

fn size(range: &Dispatch) -> Result<(usize, usize)> {
    Ok((range.obj("Rows")?.count()?, range.obj("Columns")?.count()?))
}

/// Resolve workbook, sheet and range ("A1:C3", "Sheet2!B2", or None for the used range).
fn locate(app: &App, book: Option<&str>, sheet_name: Option<&str>, range: Option<&str>) -> Result<(Dispatch, Dispatch)> {
    let book = workbook(app, book, true, false)?;
    let (from_range, cells) = range.map(split_sheet).unwrap_or((None, String::new()));
    let ws = sheet(&book, from_range.as_deref().or(sheet_name))?;
    let r = if cells.is_empty() { ws.obj("UsedRange")? } else { ws.obj_with("Range", vec![Var::str(&cells)])? };
    Ok((ws, r))
}

fn read(ws: &Dispatch, range: &Dispatch) -> Result<Table> {
    let (rows, cols) = size(range)?;
    let cut = rows > MAX_ROWS || cols > MAX_COLS;
    let range = if cut {
        range.obj_with("Resize", vec![Var::int(rows.min(MAX_ROWS) as i32), Var::int(cols.min(MAX_COLS) as i32)])?
    } else {
        range.clone()
    };
    let address = format!("{}!{}", ws.text("Name")?, address(&range)?);
    Ok(Table { address, rows: range.get("Value")?.rows()?, cut })
}

/// Read a range as a table (the sheet's used range when `range` is None).
pub fn read_range(app: &App, book: Option<&str>, sheet_name: Option<&str>, range: Option<&str>) -> Result<Table> {
    let (ws, r) = locate(app, book, sheet_name, range)?;
    read(&ws, &r)
}

/// The block `values` would cover from the top-left cell of `start`.
fn block(ws: &Dispatch, start: &str, values: &[Vec<Input>]) -> Result<Dispatch> {
    let cols = values.iter().map(Vec::len).max().unwrap_or(0);
    let corner = ws.obj_with("Range", vec![Var::str(start)])?;
    corner.obj_with("Resize", vec![Var::int(values.len() as i32), Var::int(cols as i32)])
}

fn filled(range: &Dispatch) -> Result<usize> {
    Ok(range.get("Value")?.rows()?.iter().flatten().filter(|v| !v.is_empty()).count())
}

/// How many cells that a write would cover already hold something (to ask before overwriting them). Only looks at
/// workbooks already open: it never opens a file.
pub fn occupied(app: &App, book: Option<&str>, sheet_name: Option<&str>, start: &str, values: &[Vec<Input>]) -> Result<usize> {
    let book = workbook(app, book, false, false)?;
    let (from_range, cell) = split_sheet(start);
    let ws = sheet(&book, from_range.as_deref().or(sheet_name))?;
    filled(&block(&ws, &cell, values)?)
}

/// Write values and formulas from the cell `start` ("B2", "Sheet2!A1") right and down, then read them back.
/// Cells that already hold something are only replaced with `overwrite`.
pub fn write_range(
    app: &App,
    book: Option<&str>,
    sheet_name: Option<&str>,
    start: &str,
    values: &[Vec<Input>],
    overwrite: bool,
) -> Result<Outcome> {
    if values.is_empty() || values.iter().all(Vec::is_empty) {
        bail!("no values to write");
    }
    let book = workbook(app, book, true, true)?;
    let (from_range, cell) = split_sheet(start);
    let ws = sheet(&book, from_range.as_deref().or(sheet_name))?;
    let target = block(&ws, &cell, values)?;
    if !overwrite {
        let busy = filled(&target)?;
        if busy > 0 {
            bail!("{busy} of those cells are not empty; Foxy won't overwrite them without asking");
        }
    }
    let grid: Vec<Vec<Var>> = values.iter().map(|row| row.iter().map(Input::var).collect()).collect();
    // Formula takes constants too, and reads formulas in English whatever the Windows language.
    target.put("Formula", Var::grid(&grid)?)?;
    let table = read(&ws, &target)?;
    let mismatches: Vec<String> = values
        .iter()
        .zip(&table.rows)
        .enumerate()
        .flat_map(|(r, (want, got))| {
            want.iter().zip(got).enumerate().filter(|(_, (w, g))| !w.matches(g)).map(move |(c, (w, g))| {
                format!("row {} col {}: wrote {w:?}, cell shows \"{g}\"", r + 1, c + 1)
            })
        })
        .collect();
    let (rows, cols) = (table.rows.len(), table.rows.first().map_or(0, Vec::len));
    let check = if mismatches.is_empty() {
        format!("read back, all {} cells match:\n{}", rows * cols, table.to_text())
    } else {
        format!("read back, {} cells differ ({}):\n{}", mismatches.len(), mismatches.join("; "), table.to_text())
    };
    Ok(Outcome::new(format!("wrote {rows}×{cols} cells to {}", table.address), check))
}

/// The open workbook (by name or path, opening the file if needed; the active one when None): its sheets and the
/// used range of the active sheet.
pub fn workbook_info(app: &App, which: Option<&str>) -> Result<Outcome> {
    let book = workbook(app, which, true, false)?;
    let ws = book.obj("ActiveSheet")?;
    let used = ws.obj("UsedRange")?;
    let (rows, cols) = size(&used)?;
    let summary = format!(
        "workbook {} ({}): sheets {}; active sheet {} uses {} ({rows} rows × {cols} columns)",
        book.text("Name")?,
        book.text("FullName")?,
        sheet_names(&book)?.join(", "),
        ws.text("Name")?,
        address(&used)?,
    );
    Ok(Outcome::new(summary, "read from Excel just now".into()))
}

/// Add a sheet at the end and name it.
pub fn add_sheet(app: &App, book: Option<&str>, name: &str) -> Result<Outcome> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 31 || name.contains([':', '\\', '/', '?', '*', '[', ']']) {
        bail!("\"{name}\" is not a valid sheet name (max 31 characters, none of : \\ / ? * [ ])");
    }
    let book = workbook(app, book, true, true)?;
    if sheet_names(&book)?.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        bail!("a sheet called \"{name}\" already exists");
    }
    let sheets = book.obj("Worksheets")?;
    let last = sheets.item(sheets.count()?)?;
    let new = sheets.obj_with("Add", vec![Var::missing(), Var::of(&last)])?;
    new.put("Name", Var::str(name))?;
    let names = sheet_names(&book)?;
    if !names.iter().any(|n| n == name) {
        bail!("the sheet was added but is not called \"{name}\" (sheets: {})", names.join(", "));
    }
    Ok(Outcome::new(format!("added the sheet \"{name}\""), format!("sheets now: {}", names.join(", "))))
}

/// Excel's file format number for a file extension (SaveAs needs it, the name alone doesn't change the format).
fn file_format(path: &str) -> Option<i32> {
    let ext = Path::new(path).extension()?.to_string_lossy().to_lowercase();
    Some(match ext.as_str() {
        "xlsx" => 51,
        "xlsm" => 52,
        "xlsb" => 50,
        "xls" => 56,
        "csv" => 6,
        "txt" => -4158,
        _ => return None,
    })
}

/// True when saving to `path` would replace another file.
pub fn save_would_overwrite(path: Option<&str>) -> bool {
    path.is_some_and(|p| Path::new(p.trim()).exists())
}

/// Save the workbook, or save it as `path`. An existing file is only replaced with `overwrite`.
pub fn save(app: &App, book: Option<&str>, path: Option<&str>, overwrite: bool) -> Result<Outcome> {
    let book = workbook(app, book, true, false)?;
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        None => {
            if book.text("Path")?.is_empty() {
                bail!("this workbook was never saved: give a path to save it as");
            }
            book.call("Save", Vec::new())?;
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
            // The "replace it?" question was already asked by Foxy's guard.
            let alerts = app.obj.get("DisplayAlerts").ok();
            if exists {
                app.obj.put("DisplayAlerts", Var::bool(false))?;
            }
            let saved = book.call("SaveAs", vec![Var::str(p), format]);
            if let Some(alerts) = alerts.filter(|_| exists) {
                let _ = app.obj.put("DisplayAlerts", alerts);
            }
            saved?;
        }
    }
    let full = book.text("FullName")?;
    let on_disk = std::fs::metadata(&full).map(|m| m.len()).ok();
    let saved = book.get("Saved")?.truthy();
    match on_disk {
        Some(bytes) if saved => {
            Ok(Outcome::new(format!("saved {full}"), format!("the file exists ({bytes} bytes) and Excel shows no unsaved changes")))
        }
        _ => bail!("Excel did not confirm the save of {full}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_addresses_and_values() {
        assert_eq!(split_sheet("'Sheet 1'!A1:B2"), (Some("Sheet 1".into()), "A1:B2".into()));
        assert_eq!(split_sheet("B3"), (None, "B3".into()));
        assert_eq!(first_row_number("Feuil1!B3:D9"), 3);
        assert_eq!(first_row_number("A10"), 10);
        let grid = inputs_from_json(&json!([["Name", 2.5], [true, null, "=A1"]])).unwrap();
        assert_eq!(grid[0], vec![Input::Text("Name".into()), Input::Number(2.5)]);
        assert_eq!(grid[1], vec![Input::Bool(true), Input::Empty, Input::Text("=A1".into())]);
        assert_eq!(inputs_from_json(&json!(["a", 1])).unwrap().len(), 1, "a flat list is one row");
        assert!(inputs_from_json(&json!([])).is_err());
        assert_eq!(file_format(r"C:\a\b.CSV"), Some(6));
        assert_eq!(file_format(r"C:\a\b"), None);
    }

    #[test]
    fn readback_comparison() {
        assert!(Input::Number(0.3).matches(&Value::Number(0.1 + 0.2)));
        assert!(Input::Text("42".into()).matches(&Value::Number(42.0)));
        assert!(Input::Text("=1/0".into()).matches(&Value::Number(1.0)));
        assert!(!Input::Text("=1/0".into()).matches(&Value::Error("#DIV/0!".into())));
        assert!(Input::Empty.matches(&Value::Empty));
        assert!(!Input::Text("a".into()).matches(&Value::Text("b".into())));
        let t = Table { address: "S!A2:B3".into(), rows: vec![vec![Value::Text("x".into()), Value::Number(1.0)]], cut: false };
        assert_eq!(t.to_text(), "S!A2:B3 (1 rows × 2 columns)\n2: x | 1");
    }

    /// Runs only where Excel is installed, on a new hidden instance (never the user's), with a workbook saved in
    /// %TEMP% and then closed; the instance is quit at the end.
    #[test]
    fn excel_round_trip_in_a_private_instance() {
        if !crate::com::installed(EXCEL.progid) {
            eprintln!("Excel is not installed: skipped");
            return;
        }
        let app = App::start_hidden(EXCEL).expect("start Excel");
        let result = (|| -> Result<()> {
            let book = app.obj.obj("Workbooks")?.obj_with("Add", Vec::new())?;
            let name = book.text("Name")?;
            let values = inputs_from_json(&json!([["Fox", "Age"], ["Ann", 3], ["Total", "=SUM(B2:B2)"]]))?;
            assert_eq!(occupied(&app, Some(&name), None, "A1", &values)?, 0);
            let wrote = write_range(&app, Some(&name), None, "A1", &values, false)?;
            assert!(wrote.check.contains("all 6 cells match"), "{}", wrote.check);
            assert_eq!(occupied(&app, Some(&name), None, "A1", &values)?, 6);
            assert!(write_range(&app, Some(&name), None, "A1", &values, false).is_err(), "no silent overwrite");
            write_range(&app, Some(&name), None, "A1", &values, true)?;
            let table = read_range(&app, Some(&name), None, Some("A1:B3"))?;
            assert_eq!(table.rows[2][1], Value::Number(3.0));
            add_sheet(&app, Some(&name), "Résumé")?;
            assert!(add_sheet(&app, Some(&name), "Résumé").is_err());
            let path = std::env::temp_dir().join(format!("foxy-apps-test-{}.xlsx", std::process::id()));
            let p = path.to_string_lossy().to_string();
            let saved = save(&app, Some(&name), Some(&p), false)?;
            assert!(saved.check.contains("exists"), "{}", saved.check);
            assert!(save(&app, None, Some(&p), false).is_err(), "never replaced without permission");
            book.call("Close", vec![Var::bool(false)])?;
            let _ = std::fs::remove_file(&path);
            Ok(())
        })();
        app.quit_if_started();
        result.unwrap();
    }
}
