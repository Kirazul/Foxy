//! The user's own knowledge folder (`FOXY_KNOWLEDGE_DIR`, Settings › General): guides in .txt, .md, .pdf (text
//! only) and .docx, indexed on this PC and retrieved like the built-in knowledge.
//!
//! Files are cut into passages of about [`CHUNK_CHARS`] characters at headings and paragraphs. Extracted passages
//! are cached in `%LOCALAPPDATA%\Foxy\knowledge\folder.json` with each file's size and modification time, so only
//! new or changed files are read again. Nothing leaves the PC.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::search::{DocText, Index, Scored};

/// Target passage size, in characters.
pub const CHUNK_CHARS: usize = 900;
/// Files bigger than this are skipped.
const MAX_FILE_BYTES: u64 = 40 * 1024 * 1024;
/// At most this many files are indexed.
const MAX_FILES: usize = 3000;
/// Folders deeper than this are not walked.
const MAX_DEPTH: usize = 8;
/// How often the folder is checked for changes while Foxy runs.
const RECHECK: Duration = Duration::from_secs(60);
const EXTENSIONS: &[&str] = &["txt", "md", "markdown", "pdf", "docx"];

/// One passage of a guide.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    /// The heading it sits under (or the file name).
    pub heading: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FileEntry {
    path: String,
    size: u64,
    modified: u64,
    chunks: Vec<Chunk>,
    /// Why nothing could be read (a scanned PDF, a damaged file), if so.
    #[serde(default)]
    skipped: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    files: Vec<FileEntry>,
}

/// What an update found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub files: usize,
    pub chunks: usize,
    /// Files read again this time.
    pub read: usize,
    /// Files with no readable text, with the reason.
    pub skipped: Vec<(String, String)>,
}

/// The folders to index: `FOXY_KNOWLEDGE_DIR`, several separated by `;`.
pub fn folders() -> Vec<PathBuf> {
    std::env::var("FOXY_KNOWLEDGE_DIR")
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(base).join("Foxy").join("knowledge").join("folder.json"))
}

fn stamp(meta: &std::fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, std::fs::Metadata)>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            let hidden = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
            if !hidden {
                walk(&path, depth + 1, out);
            }
        } else if meta.len() <= MAX_FILE_BYTES
            && path.extension().is_some_and(|x| EXTENSIONS.contains(&x.to_string_lossy().to_lowercase().as_str()))
        {
            out.push((path, meta));
            if out.len() >= MAX_FILES {
                return;
            }
        }
    }
}

/// The text of one supported file.
pub fn extract(path: &Path) -> Result<String> {
    let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    let bytes = std::fs::read(path)?;
    match ext.as_str() {
        "txt" | "md" | "markdown" => Ok(decode_text(&bytes)),
        "docx" => docx_text(&bytes),
        "pdf" => pdf_text(&bytes),
        other => bail!("unsupported file type .{other}"),
    }
}

/// UTF-8 (with or without BOM), UTF-16 with BOM, else Windows-1252 read as Latin-1.
fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if bytes.len() >= 2 && (bytes[..2] == [0xFF, 0xFE] || bytes[..2] == [0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| if le { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) })
            .collect();
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

/// Cuts a guide into passages at Markdown headings and blank lines, about [`CHUNK_CHARS`] each.
pub fn chunk(text: &str, title: &str) -> Vec<Chunk> {
    let mut out = Vec::new();
    let mut heading = title.to_string();
    let mut buf = String::new();
    let flush = |buf: &mut String, heading: &str, out: &mut Vec<Chunk>| {
        let t = buf.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.chars().count() >= 20 {
            out.push(Chunk { heading: heading.to_string(), text: t });
        }
        buf.clear();
    };
    for para in text.replace("\r\n", "\n").split("\n\n") {
        for line in para.lines() {
            let l = line.trim();
            if let Some(h) = l.strip_prefix('#').map(|h| h.trim_start_matches('#').trim()).filter(|h| !h.is_empty()) {
                flush(&mut buf, &heading, &mut out);
                heading = format!("{title} › {}", foxy_core::clip(h, 80));
                continue;
            }
            if !l.is_empty() {
                buf.push_str(l);
                buf.push('\n');
            }
            // A very long paragraph is cut at sentence ends.
            if buf.chars().count() > CHUNK_CHARS * 2 {
                let cut = buf.char_indices().filter(|(i, c)| *i > CHUNK_CHARS && matches!(c, '.' | '!' | '?' | '\n')).map(|(i, _)| i + 1).next();
                if let Some(cut) = cut {
                    let rest = buf.split_off(cut);
                    flush(&mut buf, &heading, &mut out);
                    buf = rest;
                }
            }
        }
        if buf.chars().count() >= CHUNK_CHARS {
            flush(&mut buf, &heading, &mut out);
        } else {
            buf.push('\n');
        }
    }
    flush(&mut buf, &heading, &mut out);
    out
}

// ---------------------------------------------------------------- .docx (a zip of XML)

/// The files of a zip archive: name -> bytes (only the ones `want` accepts).
fn unzip(bytes: &[u8], want: impl Fn(&str) -> bool) -> Result<HashMap<String, Vec<u8>>> {
    let u16le = |i: usize| -> Option<usize> { Some(u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?) as usize) };
    let u32le = |i: usize| -> Option<usize> { Some(u32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?) as usize) };
    let eocd = (0..bytes.len().saturating_sub(21)).rev().take(70_000).find(|&i| bytes[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06]));
    let eocd = eocd.ok_or_else(|| anyhow!("not a zip file"))?;
    let count = u16le(eocd + 10).ok_or_else(|| anyhow!("damaged zip"))?;
    let mut at = u32le(eocd + 16).ok_or_else(|| anyhow!("damaged zip"))?;
    let mut out = HashMap::new();
    for _ in 0..count {
        if !bytes.get(at..).is_some_and(|b| b.starts_with(&[0x50, 0x4b, 0x01, 0x02])) {
            bail!("damaged zip directory");
        }
        let method = u16le(at + 10).unwrap_or(0);
        let csize = u32le(at + 20).unwrap_or(0);
        let usize_ = u32le(at + 24).unwrap_or(0);
        let (nlen, xlen, clen) = (u16le(at + 28).unwrap_or(0), u16le(at + 30).unwrap_or(0), u16le(at + 32).unwrap_or(0));
        let local = u32le(at + 42).unwrap_or(0);
        let name = String::from_utf8_lossy(bytes.get(at + 46..at + 46 + nlen).unwrap_or_default()).into_owned();
        at += 46 + nlen + xlen + clen;
        if !want(&name) || usize_ > 64 * 1024 * 1024 {
            continue;
        }
        let lname = u16le(local + 26).unwrap_or(0);
        let lextra = u16le(local + 28).unwrap_or(0);
        let start = local + 30 + lname + lextra;
        let data = bytes.get(start..start + csize).ok_or_else(|| anyhow!("damaged zip entry {name}"))?;
        let content = match method {
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, 64 * 1024 * 1024).map_err(|e| anyhow!("{name}: {e:?}"))?,
            m => bail!("{name}: compression method {m} is not supported"),
        };
        out.insert(name, content);
    }
    Ok(out)
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#xA;", "\n").replace("&amp;", "&")
}

/// The text of a Word document, paragraph by paragraph; headings become Markdown headings.
fn docx_text(bytes: &[u8]) -> Result<String> {
    let files = unzip(bytes, |n| n == "word/document.xml")?;
    let xml = files.get("word/document.xml").ok_or_else(|| anyhow!("no word/document.xml: not a Word document"))?;
    let xml = String::from_utf8_lossy(xml);
    let mut out = String::new();
    for para in xml.split("</w:p>") {
        let heading = ["w:val=\"Heading", "w:val=\"Titre", "w:val=\"berschrift", "w:val=\"Ttulo", "w:val=\"Title"].iter().any(|h| para.contains(h));
        let mut text = String::new();
        let mut rest = para;
        while let Some(i) = rest.find('<') {
            let tag_end = rest[i..].find('>').map_or(rest.len(), |j| i + j + 1);
            let tag = &rest[i..tag_end];
            if tag.starts_with("<w:t") && !tag.starts_with("<w:tab") && !tag.starts_with("<w:tbl") && !tag.starts_with("<w:tr") && !tag.starts_with("<w:tc") {
                let close = rest[tag_end..].find("</w:t>").map_or(rest.len(), |j| tag_end + j);
                text.push_str(&xml_unescape(&rest[tag_end..close]));
                rest = &rest[close..];
                continue;
            }
            if tag.starts_with("<w:tab") || tag.starts_with("<w:br") {
                text.push(' ');
            }
            if tag == "</w:tc>" {
                text.push_str(" | ");
            }
            rest = &rest[tag_end..];
        }
        let text = text.trim();
        if !text.is_empty() {
            if heading {
                out.push_str("\n# ");
            }
            out.push_str(text);
            out.push_str("\n\n");
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- .pdf (text layer only)

/// The text of a PDF's text layer: content streams (Flate or plain) read for Tj / TJ / ' / " operators, with
/// ToUnicode maps for embedded fonts. Scanned PDFs (images only) have no text: an error says so.
fn pdf_text(bytes: &[u8]) -> Result<String> {
    if !bytes.starts_with(b"%PDF") {
        bail!("not a PDF");
    }
    let streams = pdf_streams(bytes);
    if streams.iter().any(|(dict, _)| dict.contains("/Encrypt")) || find(bytes, b"/Encrypt", 0).is_some() {
        bail!("the PDF is encrypted");
    }
    // Character maps of all fonts (codes -> text). Fonts with different maps for the same code are rare in one
    // document; the first wins.
    let mut cmap: HashMap<u32, String> = HashMap::new();
    let mut two_byte = false;
    for (_, data) in &streams {
        if let Ok(s) = std::str::from_utf8(data)
            && s.contains("begincmap")
        {
            two_byte |= s.contains("<0000> <FFFF>") || s.contains("<0000><FFFF>");
            parse_cmap(s, &mut cmap);
        }
    }
    let mut out = String::new();
    for (dict, data) in &streams {
        if dict.contains("/Image") || dict.contains("/FontFile") || dict.contains("/XRef") || dict.contains("/ObjStm") || dict.contains("/Metadata") {
            continue;
        }
        let text = String::from_utf8_lossy(data);
        if text.contains("begincmap") || !(text.contains("Tj") || text.contains("TJ")) {
            continue;
        }
        content_text(data, &cmap, two_byte, &mut out);
        out.push_str("\n\n");
    }
    let letters = out.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 20 {
        bail!("no text layer (a scanned PDF?)");
    }
    Ok(out)
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

/// Every stream with its dictionary, decompressed when Flate-encoded.
fn pdf_streams(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(s) = find(bytes, b"stream", at) {
        // "endstream" also contains "stream".
        if s >= 3 && &bytes[s - 3..s] == b"end" {
            at = s + 6;
            continue;
        }
        let dict_start = bytes[..s].windows(2).rposition(|w| w == b"<<").unwrap_or(s.saturating_sub(400));
        let dict = String::from_utf8_lossy(&bytes[dict_start.max(s.saturating_sub(2000))..s]).into_owned();
        let mut start = s + 6;
        if bytes.get(start) == Some(&b'\r') {
            start += 1;
        }
        if bytes.get(start) == Some(&b'\n') {
            start += 1;
        }
        let Some(end) = find(bytes, b"endstream", start) else { break };
        let raw = &bytes[start..end];
        let data = if dict.contains("/FlateDecode") {
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, 32 * 1024 * 1024)
                .or_else(|_| miniz_oxide::inflate::decompress_to_vec_with_limit(raw, 32 * 1024 * 1024))
                .unwrap_or_default()
        } else if dict.contains("/Filter") {
            Vec::new()
        } else {
            raw.to_vec()
        };
        out.push((dict, data));
        at = end + 9;
    }
    out
}

fn hex_bytes(h: &str) -> Vec<u8> {
    let digits: Vec<u8> = h.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits
        .chunks(2)
        .map(|p| {
            let s = std::str::from_utf8(p).unwrap_or("0");
            u8::from_str_radix(&format!("{s:0<2}"), 16).unwrap_or(0)
        })
        .collect()
}

fn utf16_hex(h: &str) -> String {
    let b = hex_bytes(h);
    let units: Vec<u16> = b.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
    String::from_utf16_lossy(&units)
}

fn code_of(h: &str) -> u32 {
    hex_bytes(h).iter().fold(0u32, |a, &b| (a << 8) | u32::from(b))
}

/// bfchar and bfrange entries of a ToUnicode CMap.
fn parse_cmap(s: &str, map: &mut HashMap<u32, String>) {
    let hexes = |line: &str| -> Vec<String> {
        let mut v = Vec::new();
        let mut rest = line;
        while let Some(i) = rest.find('<') {
            let Some(j) = rest[i..].find('>') else { break };
            v.push(rest[i + 1..i + j].to_string());
            rest = &rest[i + j + 1..];
        }
        v
    };
    for block in s.split("beginbfchar").skip(1) {
        let body = block.split("endbfchar").next().unwrap_or_default();
        let h = hexes(body);
        for pair in h.chunks(2) {
            if let [code, uni] = pair {
                map.entry(code_of(code)).or_insert_with(|| utf16_hex(uni));
            }
        }
    }
    for block in s.split("beginbfrange").skip(1) {
        let body = block.split("endbfrange").next().unwrap_or_default();
        for line in body.lines() {
            let h = hexes(line);
            if h.len() >= 3 && !line.contains('[') {
                let (lo, hi) = (code_of(&h[0]), code_of(&h[1]));
                let base: Vec<u16> = {
                    let b = hex_bytes(&h[2]);
                    b.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect()
                };
                for (k, code) in (lo..=hi.min(lo + 0xFFFF)).enumerate() {
                    let mut units = base.clone();
                    if let Some(last) = units.last_mut() {
                        *last = last.wrapping_add(k as u16);
                    }
                    map.entry(code).or_insert_with(|| String::from_utf16_lossy(&units));
                }
            }
        }
    }
}

/// Text-showing operators of one content stream.
fn content_text(data: &[u8], cmap: &HashMap<u32, String>, two_byte: bool, out: &mut String) {
    let decode = |raw: &[u8], hex: bool, out: &mut String| {
        if hex && two_byte && !cmap.is_empty() {
            for c in raw.chunks(2) {
                let code = c.iter().fold(0u32, |a, &b| (a << 8) | u32::from(b));
                if let Some(t) = cmap.get(&code) {
                    out.push_str(t);
                }
            }
        } else if !cmap.is_empty() && raw.iter().all(|b| cmap.contains_key(&u32::from(*b))) {
            for b in raw {
                out.push_str(&cmap[&u32::from(*b)]);
            }
        } else {
            out.extend(raw.iter().map(|&b| b as char));
        }
    };
    let mut i = 0;
    let n = data.len();
    let mut pending: Vec<(Vec<u8>, bool)> = Vec::new();
    while i < n {
        let c = data[i];
        match c {
            b'(' => {
                let mut depth = 1;
                let mut s = Vec::new();
                i += 1;
                while i < n && depth > 0 {
                    let ch = data[i];
                    match ch {
                        b'\\' if i + 1 < n => {
                            i += 1;
                            let e = data[i];
                            match e {
                                b'n' => s.push(b'\n'),
                                b'r' => s.push(b'\r'),
                                b't' => s.push(b'\t'),
                                b'(' | b')' | b'\\' => s.push(e),
                                b'0'..=b'7' => {
                                    let mut v = u32::from(e - b'0');
                                    for _ in 0..2 {
                                        if i + 1 < n && (b'0'..=b'7').contains(&data[i + 1]) {
                                            i += 1;
                                            v = v * 8 + u32::from(data[i] - b'0');
                                        }
                                    }
                                    s.push(v as u8);
                                }
                                _ => {}
                            }
                        }
                        b'(' => {
                            depth += 1;
                            s.push(ch);
                        }
                        b')' => {
                            depth -= 1;
                            if depth > 0 {
                                s.push(ch);
                            }
                        }
                        _ => s.push(ch),
                    }
                    i += 1;
                }
                pending.push((s, false));
                continue;
            }
            b'<' if data.get(i + 1) != Some(&b'<') => {
                let end = data[i..].iter().position(|&b| b == b'>').map_or(n, |j| i + j);
                pending.push((hex_bytes(&String::from_utf8_lossy(&data[i + 1..end])), true));
                i = end + 1;
                continue;
            }
            b'-' | b'0'..=b'9' | b'.' if !pending.is_empty() => {
                // A big negative kerning inside TJ is a word gap.
                let end = data[i..].iter().position(|b| !(b.is_ascii_digit() || *b == b'.' || *b == b'-')).map_or(n, |j| i + j);
                if let Ok(v) = std::str::from_utf8(&data[i..end]).unwrap_or("0").parse::<f32>()
                    && v < -180.0
                {
                    pending.push((b" ".to_vec(), false));
                }
                i = end.max(i + 1);
                continue;
            }
            _ => {}
        }
        if c.is_ascii_alphabetic() || c == b'\'' || c == b'"' || c == b'*' {
            let end = data[i..].iter().position(|b| !(b.is_ascii_alphabetic() || *b == b'*' || *b == b'\'' || *b == b'"')).map_or(n, |j| i + j);
            let op = &data[i..end.max(i + 1)];
            match op {
                b"Tj" | b"TJ" | b"'" | b"\"" => {
                    if op != b"Tj" && op != b"TJ" {
                        out.push('\n');
                    }
                    for (raw, hex) in pending.drain(..) {
                        if raw == b" " && !hex {
                            out.push(' ');
                        } else {
                            decode(&raw, hex, out);
                        }
                    }
                }
                b"Td" | b"TD" | b"T*" | b"ET" | b"Tm" => {
                    pending.clear();
                    if !out.ends_with('\n') && !out.ends_with(' ') {
                        out.push(if op == b"ET" || op == b"T*" { '\n' } else { ' ' });
                    }
                }
                _ => pending.clear(),
            }
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
}

// ---------------------------------------------------------------- index

fn load_cache() -> Cache {
    cache_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_cache(cache: &Cache) {
    if let Some(p) = cache_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec(cache) {
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }
}

/// Brings the cache up to date with `dirs`: new and changed files are read, removed ones dropped.
fn update(dirs: &[PathBuf], cache: &mut Cache) -> Stats {
    let mut found = Vec::new();
    for d in dirs {
        walk(d, 0, &mut found);
    }
    let old: HashMap<String, FileEntry> = std::mem::take(&mut cache.files).into_iter().map(|f| (f.path.clone(), f)).collect();
    let mut stats = Stats::default();
    for (path, meta) in found {
        let key = path.to_string_lossy().into_owned();
        let (size, modified) = (meta.len(), stamp(&meta));
        let entry = match old.get(&key) {
            Some(f) if f.size == size && f.modified == modified => f.clone(),
            _ => {
                stats.read += 1;
                let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                match extract(&path) {
                    Ok(text) => FileEntry { path: key.clone(), size, modified, chunks: chunk(&text, &title), skipped: None },
                    Err(e) => FileEntry { path: key.clone(), size, modified, chunks: Vec::new(), skipped: Some(format!("{e:#}")) },
                }
            }
        };
        if let Some(why) = &entry.skipped {
            stats.skipped.push((key, why.clone()));
        }
        stats.chunks += entry.chunks.len();
        stats.files += 1;
        cache.files.push(entry);
    }
    stats
}

struct Loaded {
    dirs: Vec<PathBuf>,
    checked: Instant,
    chunks: Vec<(String, Chunk)>,
    index: Index,
}

static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

fn build(cache: &Cache) -> (Vec<(String, Chunk)>, Index) {
    let chunks: Vec<(String, Chunk)> = cache.files.iter().flat_map(|f| f.chunks.iter().map(|c| (f.path.clone(), c.clone()))).collect();
    let index = Index::build_weighted(
        chunks.iter().map(|(_, c)| DocText { keys: vec![c.heading.as_str()], app: "", body: c.text.clone() }),
        1.0,
    );
    (chunks, index)
}

/// Indexes the folders now (also used by `foxy knowledge add`) and returns what was found.
pub fn refresh() -> Stats {
    let dirs = folders();
    let mut cache = load_cache();
    let stats = update(&dirs, &mut cache);
    save_cache(&cache);
    let (chunks, index) = build(&cache);
    if let Ok(mut l) = LOADED.lock() {
        *l = Some(Loaded { dirs, checked: Instant::now(), chunks, index });
    }
    stats
}

/// One passage found in the user's folder.
#[derive(Clone, Debug)]
pub struct Found {
    pub score: f32,
    pub path: String,
    pub chunk: Chunk,
}

/// The best passages for `query` in the user's folder (empty when no folder is set). Checks the folder for
/// changes at most once a minute.
pub fn search(query: &str, k: usize) -> Vec<Found> {
    let dirs = folders();
    if dirs.is_empty() {
        return Vec::new();
    }
    let stale = LOADED.lock().map(|l| l.as_ref().is_none_or(|l| l.dirs != dirs || l.checked.elapsed() > RECHECK)).unwrap_or(true);
    if stale {
        refresh();
    }
    let Ok(l) = LOADED.lock() else { return Vec::new() };
    let Some(l) = l.as_ref() else { return Vec::new() };
    l.index
        .search(query, k, None)
        .into_iter()
        .map(|Scored { doc, score }| Found { score, path: l.chunks[doc].0.clone(), chunk: l.chunks[doc].1.clone() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored zip with one file.
    fn zip(name: &str, content: &[u8]) -> Vec<u8> {
        let mut z = Vec::new();
        let local = 0u32;
        z.extend([0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend((content.len() as u32).to_le_bytes());
        z.extend((content.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend(0u16.to_le_bytes());
        z.extend(name.as_bytes());
        z.extend(content);
        let cd = z.len() as u32;
        z.extend([0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend((content.len() as u32).to_le_bytes());
        z.extend((content.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend([0u8; 12]);
        z.extend(local.to_le_bytes());
        z.extend(name.as_bytes());
        let cd_len = z.len() as u32 - cd;
        z.extend([0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend(cd_len.to_le_bytes());
        z.extend(cd.to_le_bytes());
        z.extend(0u16.to_le_bytes());
        z
    }

    #[test]
    fn reads_docx_paragraphs_and_headings() {
        let xml = r#"<w:document><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>VPN setup</w:t></w:r></w:p><w:p><w:r><w:t xml:space="preserve">Open the </w:t></w:r><w:r><w:t>Company &amp; VPN app.</w:t></w:r></w:p></w:body></w:document>"#;
        let text = docx_text(&zip("word/document.xml", xml.as_bytes())).unwrap();
        assert!(text.contains("# VPN setup"), "{text}");
        assert!(text.contains("Open the Company & VPN app."), "{text}");
        assert!(docx_text(b"not a zip").is_err());
    }

    #[test]
    fn reads_a_simple_pdf_text_layer() {
        let content = b"BT /F1 12 Tf 72 712 Td (Reset the router: hold the button) Tj 0 -14 Td [(for ten) -250 (seconds.)] TJ ET";
        let deflated = miniz_oxide::deflate::compress_to_vec_zlib(content, 6);
        let mut pdf = b"%PDF-1.4\n1 0 obj << /Length 10 /Filter /FlateDecode >>\nstream\n".to_vec();
        pdf.extend(&deflated);
        pdf.extend(b"\nendstream\nendobj\n%%EOF");
        let text = pdf_text(&pdf).unwrap();
        assert!(text.contains("Reset the router: hold the button"), "{text}");
        assert!(text.contains("for ten seconds."), "{text}");
        assert!(pdf_text(b"%PDF-1.4\n%%EOF").is_err(), "no text layer");
    }

    #[test]
    fn maps_cid_fonts_through_tounicode() {
        let mut map = HashMap::new();
        parse_cmap("begincmap\n2 beginbfchar\n<0003> <0020>\n<0011> <0048>\nendbfchar\n1 beginbfrange\n<0044> <0046> <0061>\nendbfrange\nendcmap", &mut map);
        let mut out = String::new();
        content_text(b"BT <00110044000300450046> Tj ET", &map, true, &mut out);
        assert_eq!(out.trim(), "Ha bc");
    }

    #[test]
    fn chunks_follow_headings_and_size() {
        let text = format!("# Printer\nThe printer is on floor 2.\n\n## Wi-Fi\nThe office network is Guest.\n\n{}", "Long sentence here. ".repeat(120));
        let c = chunk(&text, "office");
        assert_eq!(c[0].heading, "office › Printer");
        assert!(c[1].heading.ends_with("Wi-Fi") && c[1].text.contains("Guest"));
        assert!(c.iter().all(|c| c.text.chars().count() <= CHUNK_CHARS * 2 + 40), "{:?}", c.iter().map(|c| c.text.len()).collect::<Vec<_>>());
    }

    #[test]
    fn indexes_a_folder_and_finds_passages() {
        let dir = std::env::temp_dir().join(format!("foxy-kdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("printer.md"), "# Office printer\nTo print in colour, pick HP-Color-3 and set Colour to On.").unwrap();
        std::fs::write(dir.join("sub").join("vpn.txt"), "Connecting to the VPN: open FortiClient and choose Paris.").unwrap();
        std::fs::write(dir.join("ignored.exe"), "x").unwrap();
        let mut cache = Cache::default();
        let stats = update(std::slice::from_ref(&dir), &mut cache);
        assert_eq!((stats.files, stats.read), (2, 2));
        let again = update(std::slice::from_ref(&dir), &mut cache);
        assert_eq!(again.read, 0, "unchanged files are not read again");
        let (chunks, index) = build(&cache);
        let top = index.search("how do I connect to the vpn", 1, None);
        assert!(chunks[top[0].doc].1.text.contains("FortiClient"));
        let top = index.search("imprimer en couleur printer colour", 1, None);
        assert!(chunks[top[0].doc].1.text.contains("HP-Color-3"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
