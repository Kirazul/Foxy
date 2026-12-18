//! `foxy knowledge …`, `foxy learned …` and the settings reader child (`foxy --read-setting <id>`).

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use foxy_brain::knowledge::{self, docs, live, winsettings};

const USAGE: &str = "usage: foxy knowledge add <folder> | remove <folder> | search <words> | stats";

/// `foxy knowledge …`
pub fn run(args: &[String]) -> Result<i32> {
    let rest = args.get(1..).unwrap_or_default().join(" ");
    match args.first().map(String::as_str) {
        Some("add") => add(rest.trim(), true),
        Some("remove") => add(rest.trim(), false),
        Some("search") if !rest.trim().is_empty() => search(rest.trim()),
        Some("stats") => stats(),
        _ => {
            println!("{USAGE}");
            Ok(2)
        }
    }
}

/// Adds (or removes) a folder of the user's guides in `FOXY_KNOWLEDGE_DIR` and indexes it.
fn add(folder: &str, add: bool) -> Result<i32> {
    let folder = folder.trim_matches('"');
    if folder.is_empty() {
        bail!("{USAGE}");
    }
    let path = std::path::Path::new(folder);
    if add && !path.is_dir() {
        bail!("{folder} is not a folder");
    }
    let full = if add { std::fs::canonicalize(path)?.to_string_lossy().trim_start_matches(r"\\?\").to_string() } else { folder.to_string() };
    let mut list: Vec<String> = crate::config::get("FOXY_KNOWLEDGE_DIR")
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&full))
        .map(String::from)
        .collect();
    if add {
        list.push(full.clone());
    }
    let value = (!list.is_empty()).then(|| list.join(";"));
    crate::config::save(&[("FOXY_KNOWLEDGE_DIR", value.clone())])?;
    // SAFETY: single-threaded CLI path; Rust documents set_var as safe on Windows.
    unsafe {
        match &value {
            Some(v) => std::env::set_var("FOXY_KNOWLEDGE_DIR", v),
            None => std::env::remove_var("FOXY_KNOWLEDGE_DIR"),
        }
    }
    let t = Instant::now();
    let s = docs::refresh();
    println!(
        "{} {full}\nFoxy's knowledge folders: {}\n{} files, {} passages ({} read now) in {} ms",
        if add { "Added" } else { "Removed" },
        if list.is_empty() { "none".into() } else { list.join("; ") },
        s.files,
        s.chunks,
        s.read,
        t.elapsed().as_millis()
    );
    for (file, why) in &s.skipped {
        println!("  skipped {file}: {why}");
    }
    Ok(0)
}

/// Searches every layer and shows where each result comes from and how long each layer took.
fn search(query: &str) -> Result<i32> {
    let _ = live::stats(Duration::from_secs(10));
    let _ = knowledge::index();
    let _ = docs::refresh();
    let t = Instant::now();
    let built = knowledge::search_builtin(query, 5, None);
    let t_built = t.elapsed();
    let t = Instant::now();
    let system = knowledge::search_live(query, 5);
    let t_live = t.elapsed();
    let t = Instant::now();
    let guides = knowledge::search_docs(query, 3);
    let t_docs = t.elapsed();
    for (name, hits, took) in [("built-in", &built, t_built), ("this PC", &system, t_live), ("your guides", &guides, t_docs)] {
        println!("{name} ({:.2} ms):", took.as_secs_f64() * 1000.0);
        for h in hits.iter().take(3) {
            println!("  {:.2}  {}", h.score, foxy_core::clip(&h.text.replace('\n', " "), 150));
        }
    }
    println!("\nranked together:");
    for h in knowledge::search_all(query, 5, None, None) {
        println!("  {:.2} {:?}  {}", h.score, h.source, foxy_core::clip(&h.text.replace('\n', " "), 140));
    }
    let t = Instant::now();
    let first = knowledge::first_turn(query);
    println!("\nfirst turn ({} ms):\n{}", t.elapsed().as_millis(), first.as_deref().unwrap_or("(nothing close enough)"));
    let confident = knowledge::confident(query);
    println!("\nconfident locally: {confident}{}", if confident { "" } else { " (a task would look it up on the web)" });
    if !confident && let Some(q) = knowledge::web_query(query) {
        println!("web query: \"{q}\"");
    }
    Ok(0)
}

/// What each layer holds and how long it took to read.
fn stats() -> Result<i32> {
    println!("built-in: {} entries", foxy_brain::knowledge::base::entries().len());
    let t = Instant::now();
    let list = live::stats(Duration::from_secs(10));
    println!("this PC (ready in {} ms):", t.elapsed().as_millis());
    for s in list {
        println!("  {:<16} {:>5} entries  {:>5} ms{}", s.name, s.entries, s.millis, if s.cached { " (cached)" } else { "" });
    }
    let s = docs::refresh();
    println!("your guides: {} files, {} passages ({})", s.files, s.chunks, docs::folders().iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("; "));
    println!("web lookup: {}", if knowledge::web::enabled() { "on when local knowledge isn't sure (FOXY_WEB_LOOKUP=0 turns it off)" } else { "off" });
    Ok(0)
}

/// `foxy learned [forget <n>|all]`: what Foxy learned from experience.
pub fn learned(args: &[String]) -> Result<i32> {
    let Some(store) = foxy_brain::learn::Store::open() else {
        println!("learning is off (FOXY_LEARN=0)");
        return Ok(0);
    };
    match (args.first().map(String::as_str), args.get(1).map(String::as_str)) {
        (Some("forget"), Some("all")) => {
            store.forget(None)?;
            println!("Foxy forgot everything it learned.");
        }
        (Some("forget"), Some(n)) => {
            let n: usize = n.parse().map_err(|_| anyhow::anyhow!("usage: foxy learned forget <number>|all"))?;
            println!("{}", if store.forget(Some(n))? { format!("Forgot lesson {n}.") } else { format!("There is no lesson {n}.") });
        }
        (None, _) => print!("{}", store.load().export()),
        _ => {
            println!("usage: foxy learned [forget <number>|all]");
            return Ok(2);
        }
    }
    Ok(0)
}

/// The child process that reads one setting (a crashing handler only ends this process).
pub fn read_setting(id: &str) -> Result<i32> {
    let v = winsettings::read(id)?;
    println!("{v}");
    Ok(0)
}
