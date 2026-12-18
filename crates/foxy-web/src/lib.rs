//! Foxy's web engine, in plain Rust with no new dependencies: a DevTools (CDP) client of its own over a
//! WebSocket on 127.0.0.1, for a browser Foxy starts himself (Edge with its own profile). Pages are read as a
//! compact table of the accessibility tree with stable ids (in one pipelined round of calls), and actions by id
//! are exact and checked in the page.

mod b64;
pub mod browser;
pub mod cdp;
pub mod dom;
pub mod engine;
mod js;
pub mod page;
pub mod snap;
mod sha1;
pub mod user;
mod ws;

pub use browser::Browser;
pub use page::{Page, Snapshot};


/// Where words typed as an address go: an address as it is (https:// added when it has none), anything else a
/// Google search. Web searches use Google unless the user asks for another engine, whatever the browser's own
/// default is (Edge's is Bing).
pub fn address(text: &str) -> String {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    if t.contains("://") || lower.starts_with("about:") {
        return t.to_string();
    }
    let host = t.split(['/', '?', '#']).next().unwrap_or("");
    let looks_like_host = !t.contains(char::is_whitespace)
        && !host.is_empty()
        && (host.contains('.') || host.starts_with("localhost") || host.contains(':'))
        && !host.starts_with('.')
        && !host.ends_with('.');
    if looks_like_host { format!("https://{t}") } else { google(t) }
}

/// The Google results page for `query`.
pub fn google(query: &str) -> String {
    let mut q = String::new();
    for b in query.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => q.push(b as char),
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    format!("https://www.google.com/search?q={q}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_searched_on_google_and_addresses_opened() {
        assert_eq!(address("example.com/a?b=1"), "https://example.com/a?b=1");
        assert_eq!(address("http://localhost:8080/x"), "http://localhost:8080/x");
        assert_eq!(address("localhost:3000"), "https://localhost:3000");
        assert_eq!(address("red fox habitat"), "https://www.google.com/search?q=red+fox+habitat");
        assert_eq!(address("prix iPhone 17 été"), "https://www.google.com/search?q=prix+iPhone+17+%C3%A9t%C3%A9");
        assert_eq!(address("c++"), "https://www.google.com/search?q=c%2B%2B");
        assert_eq!(address("what is 2.5 + 3"), "https://www.google.com/search?q=what+is+2.5+%2B+3");
    }
}
