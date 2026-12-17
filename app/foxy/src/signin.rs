//! Browser sign-in for providers that officially let a desktop app do it without a registered secret: OAuth 2.0
//! with PKCE (RFC 7636, S256) and a loopback redirect (RFC 8252). Today that is OpenRouter
//! (<https://openrouter.ai/docs/guides/overview/auth/oauth>): localhost callbacks on any port, no app registration,
//! and the code is exchanged for a user-controlled key the user can revoke on openrouter.ai.
//!
//! The flow: listen on 127.0.0.1 (and ::1) on a random port, open the authorize page in the browser, wait (at most
//! 2 minutes, or until the user cancels) for the redirect to `/foxy/<state>?code=…`, check the state, exchange
//! the code with the verifier, answer the browser with a small "you're signed in" page. The key is never logged.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use foxy_core::i18n::{self, Msg, t, tf};

use crate::models;

/// How long Foxy waits for the browser.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// The sign-in that may still finish (0 = none). A new sign-in or a cancel makes older ones give up.
static ACTIVE: AtomicU32 = AtomicU32::new(0);

/// A PKCE pair: the secret verifier Foxy keeps, and the challenge the browser carries.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// URL-safe base64 without padding (RFC 4648 §5), as PKCE and OAuth states use.
pub fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// The S256 challenge of a verifier: BASE64URL(SHA256(ASCII(verifier))).
pub fn challenge_of(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

/// `n` bytes from the system's cryptographic random generator.
fn random(n: usize) -> Result<Vec<u8>, String> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut buf = vec![0u8; n];
    // SAFETY: buf is a valid, writable buffer of the length passed; no algorithm handle with the system RNG flag.
    let status = unsafe { BCryptGenRandom(None, &mut buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_err() {
        return Err(t(Msg::SignInNoCode).into());
    }
    Ok(buf)
}

/// A fresh verifier (32 random bytes → 43 characters) and its challenge.
pub fn pkce() -> Result<Pkce, String> {
    let verifier = b64url(&random(32)?);
    Ok(Pkce { challenge: challenge_of(&verifier), verifier })
}

/// Percent-encode everything but RFC 3986 unreserved characters.
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Undo percent-encoding (and `+` for space, as forms send it). Bad escapes are kept as they are.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(b[i + 1]) << 4 | hex(b[i + 2]));
                i += 3;
                continue;
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The redirect path for a sign-in: the state is in the path, so a stray or forged request can't match.
pub fn callback_path(state: &str) -> String {
    format!("/foxy/{state}")
}

/// OpenRouter's authorize page for this sign-in.
pub fn openrouter_url(port: u16, state: &str, challenge: &str) -> String {
    let callback = format!("http://localhost:{port}{}", callback_path(state));
    format!(
        "https://openrouter.ai/auth?callback_url={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&key_label=Foxy",
        encode(&callback)
    )
}

/// What a request to the loopback listener was.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    /// The provider sent the user back with a code.
    Code(String),
    /// The user said no (or the provider failed): its message.
    Denied(String),
    /// A redirect for another (or a forged) sign-in.
    WrongState,
    /// Anything else (favicon, a stray request): answered with 404 and ignored.
    Other,
}

/// Read the first line of an HTTP request (`GET /foxy/<state>?code=… HTTP/1.1`) for sign-in `state`.
pub fn parse_callback(request: &str, state: &str) -> Callback {
    let line = request.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (Some("GET"), Some(target)) = (parts.next(), parts.next()) else { return Callback::Other };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let Some(got) = path.strip_prefix("/foxy/") else { return Callback::Other };
    let params: Vec<(String, String)> = query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| kv.split_once('=').unwrap_or((kv, "")))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect();
    let param = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    // The path must carry this sign-in's state, and an echoed `state` parameter must agree with it.
    if !constant_eq(got, state) || param("state").is_some_and(|s| !constant_eq(&s, state)) {
        return Callback::WrongState;
    }
    if let Some(code) = param("code").filter(|c| !c.is_empty()) {
        return Callback::Code(code);
    }
    let why = param("error_description").or_else(|| param("error")).unwrap_or_else(|| "no code came back".into());
    Callback::Denied(why)
}

/// Compare without stopping at the first difference.
fn constant_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A small page for the browser tab, in Foxy's colours, light or dark like the system.
pub fn page(ok: bool, title: &str, text: &str) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mark = if ok { "&#10003;" } else { "!" };
    let lang = i18n::current();
    format!(
        "<!DOCTYPE html><html lang=\"{tag}\" dir=\"{dir}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
<title>Foxy · {t}</title><style>\
:root{{color-scheme:light dark;--bg:#FAF9F5;--card:#FFFFFF;--line:#E3E1DA;--text:#141413;--muted:#5E5D59}}\
@media (prefers-color-scheme:dark){{:root{{--bg:#262624;--card:#30302E;--line:#3E3E3B;--text:#FAF9F5;--muted:#C2C0B6}}}}\
body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--text);font:15px/1.5 'Segoe UI Variable','Segoe UI',system-ui,sans-serif}}\
.c{{background:var(--card);border:1px solid var(--line);border-radius:16px;padding:36px 44px;max-width:420px;text-align:center}}\
.m{{width:52px;height:52px;border-radius:50%;margin:0 auto 18px;display:grid;place-items:center;font-size:26px;color:#fff;background:{bg}}}\
h1{{font:400 24px Georgia,Cambria,serif;margin:0 0 8px}}p{{margin:0;color:var(--muted)}}\
</style></head><body><div class=\"c\"><div class=\"m\">{mark}</div><h1>{t}</h1><p>{x}</p></div></body></html>",
        t = esc(title),
        x = esc(text),
        tag = lang.tag(),
        dir = if lang.is_rtl() { "rtl" } else { "ltr" },
        bg = if ok { "#FF8A1F" } else { "#E5534B" },
    )
}

fn respond(mut s: TcpStream, status: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(body.as_bytes())).and_then(|_| s.flush());
}

/// Read a request's head (up to 8 KB, 3 s).
fn read_request(s: &mut TcpStream) -> String {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while buf.len() < 8192 && !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Stop waiting for sign-in `id` (the user cancelled or closed the window).
pub fn cancel(id: u32) {
    let _ = ACTIVE.compare_exchange(id, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// Sign in to `provider` through the browser: the new key, or a short reason it didn't work.
pub fn run(id: u32, provider: &str) -> Result<String, String> {
    if provider != "openrouter" {
        return Err(tf(Msg::SignInNotOffered, &[("name", &provider)]));
    }
    ACTIVE.store(id, Ordering::SeqCst);
    let result = openrouter(id);
    cancel(id);
    result
}

fn openrouter(id: u32) -> Result<String, String> {
    let pkce = pkce()?;
    let state = b64url(&random(16)?);
    let v4 = TcpListener::bind("127.0.0.1:0").map_err(|e| tf(Msg::SignInCantListen, &[("error", &e)]))?;
    let port = v4.local_addr().map_err(|e| e.to_string())?.port();
    // Browsers may try ::1 for "localhost" first: listen there too when IPv6 is on.
    let v6 = TcpListener::bind(("::1", port)).ok();
    let listeners: Vec<&TcpListener> = std::iter::once(&v4).chain(v6.as_ref()).collect();
    for l in &listeners {
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    if !foxy_face::open_url(&openrouter_url(port, &state, &pkce.challenge)) {
        return Err(t(Msg::CantOpenBrowser).into());
    }
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if ACTIVE.load(Ordering::SeqCst) != id {
            return Err(t(Msg::SignInCancelled).into());
        }
        if Instant::now() >= deadline {
            return Err(t(Msg::SignInTimeout).into());
        }
        let Some(mut stream) = listeners.iter().find_map(|l| l.accept().ok().map(|(s, _)| s)) else {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        };
        match parse_callback(&read_request(&mut stream), &state) {
            Callback::Other => respond(stream, "404 Not Found", ""),
            Callback::WrongState => respond(
                stream,
                "400 Bad Request",
                &page(false, t(Msg::PageWrongTitle), t(Msg::PageWrongText)),
            ),
            Callback::Denied(why) => {
                respond(stream, "200 OK", &page(false, t(Msg::SignInCancelled), t(Msg::PageCancelledText)));
                return Err(format!("{}: {}", t(Msg::SignInUnfinished), short(&why)));
            }
            Callback::Code(code) => {
                // Exchange first, so the page tells the truth.
                let key = exchange(&code, &pkce.verifier);
                match &key {
                    Ok(_) => respond(stream, "200 OK", &page(true, t(Msg::PageDoneTitle), t(Msg::PageDoneText))),
                    Err(e) => respond(stream, "200 OK", &page(false, t(Msg::SignInUnfinished), e)),
                }
                return key;
            }
        }
    }
}

fn short(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(120).collect();
    s.trim().to_string()
}

/// The code and verifier for the user's key (`POST /api/v1/auth/keys` → `{"key": …}`).
fn exchange(code: &str, verifier: &str) -> Result<String, String> {
    let json_str = |s: &str| s.chars().filter(|c| c.is_ascii_graphic()).filter(|c| !matches!(c, '"' | '\\')).collect::<String>();
    let body = format!(
        "{{\"code\":\"{}\",\"code_verifier\":\"{}\",\"code_challenge_method\":\"S256\"}}",
        json_str(code),
        json_str(verifier)
    );
    let mut resp = models::agent(Duration::from_secs(20))
        .post("https://openrouter.ai/api/v1/auth/keys")
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
        .map_err(|e| models::transport_error(&e.to_string(), "https://openrouter.ai"))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    if status != 200 {
        return Err(tf(Msg::SignInRefused, &[("name", &"OpenRouter"), ("error", &models::http_error(status, &text))]));
    }
    let key = models::json::parse(&text).and_then(|v| v.get("key").and_then(|k| k.as_str().map(str::to_string)));
    match key {
        Some(k) if !k.trim().is_empty() => Ok(k.trim().to_string()),
        _ => Err(tf(Msg::SignInNoKey, &[("name", &"OpenRouter")])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_7636_example() {
        // RFC 7636, appendix B.
        let verifier_bytes = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212, 37, 77, 105, 214, 191, 240, 91,
            88, 5, 88, 83, 132, 141, 121,
        ];
        let verifier = b64url(&verifier_bytes);
        assert_eq!(verifier, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(challenge_of(&verifier), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn fresh_pairs_are_random_and_well_formed() {
        let (a, b) = (pkce().unwrap(), pkce().unwrap());
        assert_ne!(a.verifier, b.verifier);
        assert_eq!(a.verifier.len(), 43, "RFC 7636 wants 43 to 128 characters");
        assert!(a.verifier.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        assert_eq!(a.challenge, challenge_of(&a.verifier));
    }

    #[test]
    fn base64url_has_no_padding() {
        assert_eq!(b64url(b""), "");
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"fo"), "Zm8");
        assert_eq!(b64url(b"foo"), "Zm9v");
        assert_eq!(b64url(&[0xFB, 0xFF]), "-_8");
    }

    #[test]
    fn the_authorize_url_carries_the_callback_and_challenge() {
        let u = openrouter_url(51234, "st8", "chal");
        assert!(u.starts_with("https://openrouter.ai/auth?callback_url=http%3A%2F%2Flocalhost%3A51234%2Ffoxy%2Fst8&"));
        assert!(u.contains("code_challenge=chal&code_challenge_method=S256"));
        assert!(u.contains("state=st8"));
    }

    #[test]
    fn callbacks_are_parsed_and_states_checked() {
        let ok = "GET /foxy/abc123?code=c0de%2Bx HTTP/1.1\r\nHost: localhost:5000\r\n\r\n";
        assert_eq!(parse_callback(ok, "abc123"), Callback::Code("c0de+x".into()));
        let echoed = "GET /foxy/abc123?code=k&state=abc123 HTTP/1.1\r\n\r\n";
        assert_eq!(parse_callback(echoed, "abc123"), Callback::Code("k".into()));
        assert_eq!(parse_callback(ok, "abc124"), Callback::WrongState, "another sign-in's redirect is refused");
        let forged = "GET /foxy/abc123?code=k&state=evil HTTP/1.1\r\n\r\n";
        assert_eq!(parse_callback(forged, "abc123"), Callback::WrongState);
        let denied = "GET /foxy/abc123?error=access_denied&error_description=User+said+no HTTP/1.1\r\n\r\n";
        assert_eq!(parse_callback(denied, "abc123"), Callback::Denied("User said no".into()));
        assert_eq!(parse_callback("GET /favicon.ico HTTP/1.1\r\n\r\n", "abc123"), Callback::Other);
        assert_eq!(parse_callback("POST /foxy/abc123?code=k HTTP/1.1\r\n\r\n", "abc123"), Callback::Other);
        assert_eq!(parse_callback("", "abc123"), Callback::Other);
    }

    #[test]
    fn percent_coding_round_trips() {
        assert_eq!(encode("http://localhost:1/a b"), "http%3A%2F%2Flocalhost%3A1%2Fa%20b");
        assert_eq!(decode("http%3A%2F%2Fx%2Fa%20b+c"), "http://x/a b c");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
    }

    #[test]
    fn the_page_escapes_text() {
        let p = page(false, "<b>", "a & b");
        assert!(p.contains("&lt;b&gt;") && p.contains("a &amp; b") && !p.contains("<b>"));
    }

    #[test]
    fn cancel_only_stops_its_own_sign_in() {
        ACTIVE.store(7, Ordering::SeqCst);
        cancel(6);
        assert_eq!(ACTIVE.load(Ordering::SeqCst), 7);
        cancel(7);
        assert_eq!(ACTIVE.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn other_providers_are_refused_without_opening_anything() {
        assert!(run(99, "anthropic").is_err());
    }
}
