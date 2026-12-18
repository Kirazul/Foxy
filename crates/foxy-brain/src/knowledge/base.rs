//! Foxy's built-in knowledge base: how to do things on Windows and in common apps and sites.
//!
//! The source is plain text in `crates/foxy-brain/data/kb/*.txt`, compressed into foxy.exe by `build.rs`
//! (DEFLATE) and parsed once, the first time it is needed. One entry per procedure, easy to extend:
//!
//! ```text
//! ; a comment
//! @src MS Learn: Launch Windows Settings, 2026-12-18    <- default source for the entries that follow
//! == Open Bluetooth settings                            <- a block entry: its title
//! id: settings-bluetooth                                <- unique, stable id (lowercase, a-z 0-9 - . : +)
//! aka: turn on bluetooth | pair headphones | paramètres Bluetooth | Bluetooth-Einstellungen | البلوتوث
//! app: Settings                                         <- the app (the same names as the app tips)
//! do: ms-settings:bluetooth                             <- a direct command: a launch_app target, keys, a URL
//! steps: Bluetooth & devices > Bluetooth switch (FR: Bluetooth et appareils).
//! note: anything else worth knowing
//!
//! @set explorer File Explorer                           <- line entries below: id prefix and app
//! - ctrl+shift+n :: New folder | nouveau dossier | Neuer Ordner :: optional note
//! ```
//!
//! A line entry's id is `<prefix>:<keys>`. `aka:`, `steps:` and `note:` may repeat (they add up). Every entry
//! has a source (`src:` or the last `@src`), with the date it was checked.

use std::sync::OnceLock;

/// One procedure.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub aliases: Vec<String>,
    pub app: String,
    /// A direct command: a `launch_app` target (ms-settings:…, shell:…, a URL, a program), or keys.
    pub command: String,
    pub steps: String,
    pub note: String,
    pub source: String,
}

impl Entry {
    /// The entry as the model sees it: one compact line or two.
    pub fn render(&self) -> String {
        let mut out = self.title.clone();
        if !self.app.is_empty() && !self.title.to_lowercase().contains(&self.app.to_lowercase()) {
            out.push_str(&format!(" ({})", self.app));
        }
        if !self.command.is_empty() {
            out.push_str(&format!(": {}", self.command));
        }
        if !self.steps.is_empty() {
            out.push_str(if self.command.is_empty() { ": " } else { ". " });
            out.push_str(&self.steps);
        }
        if !self.note.is_empty() {
            out.push_str(&format!(" Note: {}", self.note));
        }
        out
    }
}

/// A problem in the knowledge source, with its line.
#[derive(Debug, PartialEq)]
pub struct ParseError {
    pub file: String,
    pub line: usize,
    pub what: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.line, self.what)
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | ':' | '+' | '_' | '/' | '='))
}

fn push_text(to: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if !to.is_empty() {
        to.push(' ');
    }
    to.push_str(text);
}

/// Parses one source file. Errors on unknown fields, missing ids, titles or sources, and malformed lines.
pub fn parse(file: &str, text: &str) -> Result<Vec<Entry>, ParseError> {
    let err = |line: usize, what: String| ParseError { file: file.to_string(), line, what };
    let mut out: Vec<Entry> = Vec::new();
    let mut current: Option<(usize, Entry)> = None;
    let mut src = String::new();
    let mut set: Option<(String, String)> = None;
    let finish = |cur: Option<(usize, Entry)>, out: &mut Vec<Entry>, src: &str| -> Result<(), ParseError> {
        if let Some((line, mut e)) = cur {
            if e.id.is_empty() {
                return Err(err(line, format!("\"{}\" has no id", e.title)));
            }
            if e.source.is_empty() {
                e.source = src.to_string();
            }
            if e.source.is_empty() {
                return Err(err(line, format!("{} has no source", e.id)));
            }
            out.push(e);
        }
        Ok(())
    };
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(title) = line.strip_prefix("==") {
            finish(current.take(), &mut out, &src)?;
            let title = title.trim();
            if title.is_empty() {
                return Err(err(n, "empty title".into()));
            }
            current = Some((n, Entry { title: title.to_string(), ..Default::default() }));
            set = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("@src") {
            src = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("@set") {
            finish(current.take(), &mut out, &src)?;
            let rest = rest.trim();
            let (prefix, app) = rest.split_once(char::is_whitespace).ok_or_else(|| err(n, "@set needs a prefix and an app".into()))?;
            if !valid_id(prefix) {
                return Err(err(n, format!("bad id prefix {prefix}")));
            }
            set = Some((prefix.to_string(), app.trim().to_string()));
            continue;
        }
        if let Some(rest) = line.strip_prefix("+ ") {
            // More aliases for an entry defined elsewhere: "+ <id> :: alias | alias" (merged by `merge`).
            finish(current.take(), &mut out, &src)?;
            set = None;
            let (id, names) = rest.split_once("::").ok_or_else(|| err(n, "expected \"+ id :: alias | alias\"".into()))?;
            out.push(Entry {
                id: format!("+{}", id.trim()),
                aliases: names.split('|').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
                source: src.clone(),
                ..Default::default()
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix("- ") {
            finish(current.take(), &mut out, &src)?;
            let Some((prefix, app)) = &set else { return Err(err(n, "a line entry needs an @set before it".into())) };
            let mut parts = rest.splitn(3, "::");
            let keys = parts.next().unwrap_or_default().trim();
            let names = parts.next().ok_or_else(|| err(n, "a line entry needs \"keys :: title\"".into()))?;
            let note = parts.next().unwrap_or_default().trim();
            let mut names = names.split('|').map(str::trim).filter(|s| !s.is_empty());
            let title = names.next().ok_or_else(|| err(n, "a line entry needs a title".into()))?;
            if keys.is_empty() {
                return Err(err(n, "a line entry needs keys".into()));
            }
            if src.is_empty() {
                return Err(err(n, "a line entry needs an @src before it".into()));
            }
            let id = format!("{prefix}:{}", keys.to_lowercase().replace(' ', "_"));
            out.push(Entry {
                id,
                title: title.to_string(),
                aliases: names.map(str::to_string).collect(),
                app: app.clone(),
                command: keys.to_string(),
                note: note.to_string(),
                source: src.clone(),
                ..Default::default()
            });
            continue;
        }
        let Some((_, e)) = current.as_mut() else { return Err(err(n, format!("text outside an entry: {line}"))) };
        let (field, value) = line.split_once(':').ok_or_else(|| err(n, format!("expected \"field: value\": {line}")))?;
        let value = value.trim();
        match field.trim() {
            "id" => {
                if !valid_id(value) {
                    return Err(err(n, format!("bad id {value}")));
                }
                e.id = value.to_string();
            }
            "aka" => e.aliases.extend(value.split('|').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)),
            "app" => e.app = value.to_string(),
            "do" => e.command = value.to_string(),
            "steps" => push_text(&mut e.steps, value),
            "note" => push_text(&mut e.note, value),
            "src" => e.source = value.to_string(),
            other => return Err(err(n, format!("unknown field {other}"))),
        }
    }
    finish(current.take(), &mut out, &src)?;
    Ok(out)
}

/// The compressed knowledge source (`build.rs`): files joined with "\u{1}name\n" headers.
const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/kb.deflate"));

/// Size of the compressed knowledge inside foxy.exe, in bytes.
pub fn packed_size() -> usize {
    PACKED.len()
}

/// The source files, unpacked: (file name, text).
pub fn sources() -> Vec<(String, String)> {
    let bytes = miniz_oxide::inflate::decompress_to_vec(PACKED).unwrap_or_default();
    let text = String::from_utf8(bytes).unwrap_or_default();
    text.split('\u{1}')
        .filter(|s| !s.is_empty())
        .filter_map(|part| part.split_once('\n').map(|(name, body)| (name.to_string(), body.to_string())))
        .collect()
}

/// Folds "+ id" alias lines into their entries. Returns the entries and the ids of alias lines with no entry.
pub fn merge(parsed: Vec<Entry>) -> (Vec<Entry>, Vec<String>) {
    let (extra, mut entries): (Vec<Entry>, Vec<Entry>) = parsed.into_iter().partition(|e| e.id.starts_with('+'));
    let at: std::collections::HashMap<String, usize> = entries.iter().enumerate().map(|(i, e)| (e.id.clone(), i)).collect();
    let mut orphans = Vec::new();
    for x in extra {
        match at.get(&x.id[1..]) {
            Some(&i) => entries[i].aliases.extend(x.aliases),
            None => orphans.push(x.id[1..].to_string()),
        }
    }
    (entries, orphans)
}

/// Every built-in entry (parsed once). A file with an error is skipped here; the tests reject it.
pub fn entries() -> &'static [Entry] {
    static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
    ENTRIES.get_or_init(|| merge(sources().iter().flat_map(|(name, text)| parse(name, text).unwrap_or_default()).collect()).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blocks_and_lines() {
        let text = "\
; comment
@src test, 2026-12-18
== Open Bluetooth settings
id: settings-bluetooth
aka: turn on bluetooth | paramètres Bluetooth
aka: Bluetooth-Einstellungen
app: Settings
do: ms-settings:bluetooth
steps: Bluetooth & devices.
steps: Then the switch.

@set explorer File Explorer
- ctrl+shift+n :: New folder | nouveau dossier :: in the folder in front
- f2 :: Rename
";
        let e = parse("t.txt", text).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].id, "settings-bluetooth");
        assert_eq!(e[0].aliases, vec!["turn on bluetooth", "paramètres Bluetooth", "Bluetooth-Einstellungen"]);
        assert_eq!(e[0].steps, "Bluetooth & devices. Then the switch.");
        assert_eq!(e[0].source, "test, 2026-12-18");
        assert_eq!(e[1].id, "explorer:ctrl+shift+n");
        assert_eq!(e[1].app, "File Explorer");
        assert_eq!(e[1].note, "in the folder in front");
        assert_eq!(e[2].render(), "Rename (File Explorer): f2");
        assert_eq!(e[0].render(), "Open Bluetooth settings: ms-settings:bluetooth. Bluetooth & devices. Then the switch.");
    }

    #[test]
    fn rejects_malformed_sources() {
        assert!(parse("t", "== x\naka: y").unwrap_err().what.contains("no id"));
        assert!(parse("t", "== x\nid: x").unwrap_err().what.contains("no source"));
        assert!(parse("t", "@src s\n== x\nid: x\nfoo: y").unwrap_err().what.contains("unknown field"));
        assert!(parse("t", "@src s\n- a :: b").unwrap_err().what.contains("@set"));
        assert!(parse("t", "@src s\n== x\nid: Bad Id").is_err());
        assert_eq!(parse("t", "@src s\nstray").unwrap_err().line, 2);
    }
}
