//! The user's web search engine: Google unless they say otherwise. `FOXY_SEARCH_ENGINE` sets it; a lasting
//! request ("no, use Bing", "toujours avec DuckDuckGo", "from now on search with Ecosia") is learned into
//! `%LOCALAPPDATA%\Foxy\environment.json`; a one-off "search cats on Bing" is not.

use std::path::PathBuf;

/// Search engines: (key, display name, search address before the query).
const ENGINES: &[(&str, &str, &str)] = &[
    ("google", "Google", "https://www.google.com/search?q="),
    ("bing", "Bing", "https://www.bing.com/search?q="),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
    ("ecosia", "Ecosia", "https://www.ecosia.org/search?q="),
    ("brave", "Brave Search", "https://search.brave.com/search?q="),
    ("qwant", "Qwant", "https://www.qwant.com/?q="),
    ("startpage", "Startpage", "https://www.startpage.com/do/search?q="),
    ("yahoo", "Yahoo", "https://search.yahoo.com/search?p="),
    ("perplexity", "Perplexity", "https://www.perplexity.ai/search?q="),
];

/// The engine a word names ("ddg", "Bing"…).
pub fn key(word: &str) -> Option<&'static str> {
    let w = word.trim().to_lowercase();
    let w = match w.as_str() {
        "ddg" | "duck duck go" | "duck" => "duckduckgo",
        "brave search" => "brave",
        other => other,
    };
    ENGINES.iter().find(|e| e.0 == w).map(|e| e.0)
}

/// Display name of an engine key (Google for an unknown one).
pub fn name(key: &str) -> &'static str {
    ENGINES.iter().find(|e| e.0 == key).map_or("Google", |e| e.1)
}

/// The search address for `query` on `engine`.
pub fn url_on(engine: &str, query: &str) -> String {
    let prefix = ENGINES.iter().find(|e| e.0 == engine).map_or(ENGINES[0].2, |e| e.2);
    let mut q = String::new();
    for b in query.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => q.push(b as char),
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    format!("{prefix}{q}")
}

/// The search address for `query` on the user's engine.
pub fn search_url(query: &str) -> String {
    url_on(&search_engine(), query)
}

fn prefs_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|d| PathBuf::from(d).join("Foxy").join("environment.json"))
}

fn read_prefs() -> serde_json::Value {
    prefs_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| serde_json::json!({}))
}

/// The user's engine key: `FOXY_SEARCH_ENGINE`, else what they asked for before, else "google".
pub fn search_engine() -> String {
    if let Some(k) = std::env::var("FOXY_SEARCH_ENGINE").ok().as_deref().and_then(key) {
        return k.into();
    }
    read_prefs()["search_engine"].as_str().and_then(key).unwrap_or("google").to_string()
}

/// An engine the user asks to keep using in `text`. A one-off ("search cats on Bing") isn't a preference.
pub fn preference(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let engine = words.iter().find_map(|w| key(w))?;
    const LASTING: &[&str] = &[
        "no", "non", "nope", "instead", "plutôt", "plutot", "always", "toujours", "prefer", "préfère", "prefere", "default",
        "défaut", "defaut", "désormais", "desormais", "nein", "immer", "siempre", "prefiero",
    ];
    let lasting = words.iter().any(|w| LASTING.contains(w)) || lower.contains("from now on") || lower.contains("à partir de maintenant");
    let about_search = ["search", "cherche", "recherche", "engine", "moteur", "suche", "busca", "use", "utilise", "with", "avec"].iter().any(|k| lower.contains(k));
    (lasting && about_search).then_some(engine)
}

/// Learns a lasting search-engine preference from what the user said (a request or a correction).
pub fn learn_from(text: &str) {
    let Some(engine) = preference(text) else { return };
    let mut p = read_prefs();
    if p["search_engine"].as_str() == Some(engine) {
        return;
    }
    p["search_engine"] = serde_json::json!(engine);
    if let Some(path) = prefs_path() {
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")));
        if let Ok(b) = serde_json::to_vec_pretty(&p) {
            let _ = std::fs::write(path, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lasting_requests_only() {
        assert_eq!(preference("non, utilise Bing pour chercher"), Some("bing"));
        assert_eq!(preference("always search with DuckDuckGo"), Some("duckduckgo"));
        assert_eq!(preference("search cats on bing"), None, "a one-off");
        assert_eq!(preference("open notepad"), None);
        assert_eq!(key("DDG"), Some("duckduckgo"));
        assert_eq!(name("nope"), "Google");
    }

    #[test]
    fn addresses_per_engine() {
        assert_eq!(url_on("google", "red fox"), "https://www.google.com/search?q=red+fox");
        assert_eq!(url_on("bing", "c++"), "https://www.bing.com/search?q=c%2B%2B");
        assert_eq!(url_on("unknown", "x"), "https://www.google.com/search?q=x");
    }
}
