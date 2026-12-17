//! Link safety: where a link really goes, and when following it needs the user's OK.
//!
//! Browsers expose a link's target URL as its UI Automation value, so the guard can judge the real destination
//! instead of the visible text. Rules, from the classic phishing tells:
//! - Anywhere: the text shows one site and the link goes to another; a `user@host` trick; punycode or a raw IP
//!   address for another site; a well-known brand used as a subdomain of a stranger's site; `data:`, `file:` and
//!   `vbscript:` links.
//! - In mail and chat apps (desktop or web), links are suspicious by default: a short link, a script link, or any
//!   site Foxy doesn't know needs the user's OK, with the real destination shown on the card.
//!
//! Redirect wrappers (Outlook Safe Links, Google's `/url?q=`, Facebook's `l.php?u=`) are unwrapped first, so the
//! card shows where the link finally goes.

use foxy_core::{Element, Scene, clip};

/// Desktop mail and chat apps, where links come from other people (lowercase exe names).
const MESSAGE_APPS: &[&str] = &[
    "outlook.exe", "olk.exe", "thunderbird.exe", "hxoutlook.exe", "mailspring.exe", "em client.exe", "mailclient.exe",
    "whatsapp.exe", "whatsapp.root.exe", "telegram.exe", "discord.exe", "slack.exe", "ms-teams.exe", "teams.exe",
    "signal.exe", "messenger.exe",
];

/// Web mail and chat sites (host suffixes), where links come from other people.
const MESSAGE_SITES: &[&str] = &[
    "mail.google.com", "outlook.live.com", "outlook.office.com", "outlook.office365.com", "mail.yahoo.com",
    "mail.proton.me", "mail.aol.com", "mail.zoho.com", "web.whatsapp.com", "web.telegram.org", "discord.com",
    "app.slack.com", "teams.microsoft.com", "teams.live.com", "messenger.com", "webmail.free.fr", "mail.orange.fr",
    "mail.sfr.fr", "laposte.net", "gmx.com", "gmx.fr",
];

/// Sites whose links are everyday and safe to follow from a message (registrable domains).
const FAMILIAR_SITES: &[&str] = &[
    "google.com", "youtube.com", "youtu.be", "gmail.com", "microsoft.com", "live.com", "office.com",
    "microsoft365.com", "sharepoint.com", "onedrive.com", "office365.com", "teams.microsoft.com", "bing.com",
    "apple.com", "icloud.com", "amazon.com", "amazon.fr", "github.com", "gitlab.com", "linkedin.com",
    "wikipedia.org", "x.com", "twitter.com", "facebook.com", "instagram.com", "whatsapp.com", "netflix.com",
    "spotify.com", "reddit.com", "dropbox.com", "zoom.us", "notion.so", "figma.com", "canva.com", "slack.com",
    "discord.com", "discord.gg", "telegram.org", "t.me", "stackoverflow.com", "openai.com", "chatgpt.com",
    "anthropic.com", "claude.ai", "mozilla.org", "gouv.fr", "service-public.fr",
];

/// Link shorteners: the visible link hides where it goes.
const SHORTENERS: &[&str] = &[
    "bit.ly", "tinyurl.com", "goo.gl", "ow.ly", "is.gd", "buff.ly", "rebrand.ly", "cutt.ly", "shorturl.at", "rb.gy",
    "tiny.cc", "t.ly", "s.id", "v.gd", "shorturl.gg", "lnkd.in", "t.co",
];

/// Brands phishing mails imitate most, by the first label of their real site ("paypal" for paypal.com).
const BRANDS: &[&str] = &[
    "paypal", "microsoft", "office365", "outlook", "apple", "icloud", "google", "gmail", "amazon", "netflix",
    "facebook", "instagram", "whatsapp", "linkedin", "dhl", "fedex", "ups", "chase", "wellsfargo", "binance",
    "coinbase", "metamask", "laposte", "ameli", "impots", "chronopost", "colissimo", "sfr",
];

/// Second-level labels under country domains: "co.uk", "com.tn", "gouv.fr" are one suffix.
const SECOND_LEVEL: &[&str] = &["co", "com", "net", "org", "gov", "gouv", "edu", "ac", "or", "ne", "go"];

/// Domain endings treated as a site name when a link's text shows a bare domain ("paypal.com", not "report.pdf").
const TEXT_TLDS: &[&str] = &[
    "com", "net", "org", "io", "co", "fr", "de", "uk", "us", "ca", "be", "ch", "tn", "ma", "dz", "es", "it", "nl",
    "eu", "info", "biz", "app", "dev", "ai", "me", "tv", "gov", "edu", "xyz", "top", "online", "site", "shop", "ru",
    "cn", "br", "in", "jp",
];

/// The parts of a URL the rules need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Url {
    pub scheme: String,
    /// Lowercase host without port, user info or trailing dot ("" for `mailto:`, `data:`…).
    pub host: String,
    /// "user@" before the host: `https://paypal.com@evil.example/` goes to evil.example.
    pub userinfo: bool,
    pub full: String,
}

/// Parses an absolute URL; None for relative links and plain text.
pub(crate) fn parse(url: &str) -> Option<Url> {
    let url = url.trim();
    let (scheme, rest) = url.split_once(':')?;
    let scheme_ok = scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let (host, userinfo) = match rest.strip_prefix("//") {
        Some(after) => {
            let authority = &after[..after.find(['/', '?', '#', '\\']).unwrap_or(after.len())];
            let (userinfo, hostport) = match authority.rfind('@') {
                Some(i) => (true, &authority[i + 1..]),
                None => (false, authority),
            };
            let host = if let Some(v6) = hostport.strip_prefix('[') {
                v6.split(']').next().unwrap_or_default()
            } else {
                hostport.split(':').next().unwrap_or_default()
            };
            (host.trim_end_matches('.').to_lowercase(), userinfo)
        }
        None => (String::new(), false),
    };
    Some(Url { scheme, host, userinfo, full: url.to_string() })
}

/// The registrable part of a host, the site's real name: "mail.google.com" -> "google.com",
/// "www.bbc.co.uk" -> "bbc.co.uk", "impots.gouv.fr" -> "impots.gouv.fr". IP addresses stay whole.
pub(crate) fn site(host: &str) -> String {
    if is_ip(host) {
        return host.to_string();
    }
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    let n = labels.len();
    let keep = if n >= 3 && labels[n - 1].len() == 2 && SECOND_LEVEL.contains(&labels[n - 2]) { 3 } else { 2 };
    labels[n.saturating_sub(keep)..].join(".")
}

fn is_ip(host: &str) -> bool {
    host.contains(':') || (host.split('.').count() == 4 && host.split('.').all(|p| p.parse::<u8>().is_ok()))
}

/// True when `host` is `domain` or one of its subdomains.
fn on(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

/// Minimal percent-decoding (enough for a URL inside a query parameter).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The value of query parameter `name` in `url`, decoded.
fn query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k.eq_ignore_ascii_case(name)).then(|| percent_decode(v))
    })
}

/// Where a link finally goes: redirect wrappers (Outlook Safe Links, Google's /url, Facebook's l.php) unwrapped,
/// up to three levels.
pub(crate) fn destination(url: &str) -> Option<Url> {
    let mut current = parse(url)?;
    for _ in 0..3 {
        let h = current.host.as_str();
        let inner = if h.ends_with("safelinks.protection.outlook.com") {
            query_param(&current.full, "url")
        } else if (site(h).starts_with("google.") && current.full.contains("/url?")) || on(h, "l.facebook.com") || on(h, "l.instagram.com") {
            query_param(&current.full, "q").or_else(|| query_param(&current.full, "url")).or_else(|| query_param(&current.full, "u"))
        } else {
            None
        };
        match inner.as_deref().and_then(parse).filter(|u| !u.host.is_empty()) {
            Some(next) => current = next,
            None => break,
        }
    }
    Some(current)
}

/// The first web address shown in a link's text ("www.paypal.com", "https://bank.example/login"), as a host.
pub(crate) fn host_in_text(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|word| {
        let w = word.trim_matches(|c: char| matches!(c, '(' | ')' | '<' | '>' | '"' | '\'' | ',' | ';' | '[' | ']'));
        let w = w.trim_end_matches(['.', ':', '!', '?']);
        let lower = w.to_lowercase();
        let explicit = lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.");
        let bare = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")).unwrap_or(&lower);
        let host = bare.split(['/', '?', '#', ':']).next().unwrap_or_default().trim_end_matches('.');
        let labels: Vec<&str> = host.split('.').collect();
        let well_formed = labels.len() >= 2
            && labels.iter().all(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-'))
            && labels.last().is_some_and(|t| t.chars().all(|c| c.is_ascii_alphabetic()));
        let tld_ok = explicit || labels.last().is_some_and(|t| TEXT_TLDS.contains(t));
        (well_formed && tld_ok && !host.contains('@')).then(|| host.to_string())
    })
}

/// True when the window in front is a mail or chat app, or a browser showing a web mail or chat site.
pub(crate) fn in_messages(scene: &Scene) -> bool {
    let exe = scene.process.trim().to_lowercase();
    if MESSAGE_APPS.contains(&exe.as_str()) {
        return true;
    }
    scene.page_url().and_then(parse).is_some_and(|u| MESSAGE_SITES.iter().any(|s| on(&u.host, s)))
}

/// A brand's name used as a label of a stranger's site: "paypal.com.secure-login.example", and with `hyphenated`
/// also inside the site's own name, "microsoft-verify.top" (legitimate sites do that too, e.g. google-analytics.com,
/// so that part is only used where links are suspicious anyway).
fn borrowed_brand(host: &str, hyphenated: bool) -> Option<&'static str> {
    let real = site(host);
    let real_name = real.split('.').next().unwrap_or_default();
    let others = &host[..host.len() - real.len()];
    let own = real_name.split('-').filter(|_| hyphenated && real_name.contains('-'));
    let tokens = others.split(['.', '-']).chain(own);
    tokens.filter(|t| !t.is_empty()).find_map(|t| BRANDS.iter().copied().find(|b| *b == t && *b != real_name))
}

/// Why following `e`, a link, needs the user's OK (the real destination included). None when the element is not a
/// link with a known target, or the target looks fine here.
pub(crate) fn concern(e: &Element, scene: &Scene) -> Option<String> {
    if e.role != "link" {
        return None;
    }
    let target = destination(e.value.as_deref()?)?;
    let shown = clip(target.full.split_once("://").map_or(target.full.as_str(), |(_, r)| r), 90);
    let page_host = scene.page_url().and_then(parse).map(|u| u.host).unwrap_or_default();
    let same_site = !page_host.is_empty() && !target.host.is_empty() && site(&page_host) == site(&target.host);
    let messages = in_messages(scene);

    match target.scheme.as_str() {
        "data" | "file" | "vbscript" => return Some(format!("the link opens a {}: address, not a web page", target.scheme)),
        "javascript" if messages => return Some("the link in this message runs a script".into()),
        "http" | "https" => {}
        _ => return None,
    }
    let host = target.host.as_str();
    if host.is_empty() {
        return None;
    }
    if let Some(text_host) = host_in_text(&e.name)
        && site(&text_host) != site(host)
    {
        return Some(format!("the link text shows {text_host} but it goes to {shown}"));
    }
    if target.userinfo {
        return Some(format!("the link hides its real site behind an @: it goes to {shown}"));
    }
    if same_site {
        return None;
    }
    if host.split('.').any(|l| l.starts_with("xn--")) {
        return Some(format!("the link goes to a look-alike (punycode) address: {shown}"));
    }
    if is_ip(host) && messages {
        return Some(format!("the link goes to a bare IP address: {shown}"));
    }
    if let Some(brand) = borrowed_brand(host, messages) {
        return Some(format!("the link uses the name \"{brand}\" but goes to {}: {shown}", site(host)));
    }
    if messages {
        if SHORTENERS.iter().any(|s| on(host, s)) {
            return Some(format!("a short link in a message hides where it goes: {shown}"));
        }
        if !FAMILIAR_SITES.iter().any(|s| on(host, s)) {
            return Some(format!("a link in a message goes to {}, a site Foxy doesn't know: {shown}", site(host)));
        }
    }
    None
}

/// The guard's concern about opening `url` directly (launch_app): tricks that hide the real site.
pub(crate) fn launch_concern(url: &str) -> Option<String> {
    let u = parse(url)?;
    match u.scheme.as_str() {
        "data" | "javascript" | "vbscript" => return Some(format!("opening a {}: address runs code in the browser", u.scheme)),
        "http" | "https" => {}
        _ => return None,
    }
    if u.userinfo {
        return Some(format!("the address hides its real site behind an @: it goes to {}", u.host));
    }
    if u.host.split('.').any(|l| l.starts_with("xn--")) {
        return Some(format!("the address is a look-alike (punycode) site: {}", u.host));
    }
    if let Some(brand) = borrowed_brand(&u.host, false) {
        return Some(format!("the address uses the name \"{brand}\" but is on {}", site(&u.host)));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxy_core::Rect;

    fn link(name: &str, url: &str) -> Element {
        Element { id: 2, role: "link".into(), name: name.into(), value: Some(url.into()), enabled: true, ..Default::default() }
    }

    /// A browser scene showing `page`.
    fn browser(page: &str) -> Scene {
        let doc = Element {
            id: 1,
            role: "document".into(),
            value: Some(page.into()),
            rect: Rect::new(0, 0, 800, 600),
            ..Default::default()
        };
        Scene { process: "msedge.exe".into(), elements: vec![doc], ..Default::default() }
    }

    #[test]
    fn parses_hosts_user_info_and_ports() {
        let u = parse("HTTPS://user:pw@Evil.Example:8443/path?q=1").unwrap();
        assert_eq!((u.scheme.as_str(), u.host.as_str(), u.userinfo), ("https", "evil.example", true));
        assert_eq!(parse("https://paypal.com@evil.example/").unwrap().host, "evil.example");
        assert_eq!(parse("http://[::1]:80/").unwrap().host, "::1");
        assert_eq!(parse("mailto:a@b.c").unwrap().host, "");
        assert!(parse("/relative/path").is_none());
        assert!(parse("C:\\x").is_none());
    }

    #[test]
    fn sites_are_registrable_domains() {
        assert_eq!(site("mail.google.com"), "google.com");
        assert_eq!(site("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site("impots.gouv.fr"), "impots.gouv.fr");
        assert_eq!(site("www.google.com.tn"), "google.com.tn");
        assert_eq!(site("localhost"), "localhost");
        assert_eq!(site("192.168.1.1"), "192.168.1.1");
    }

    #[test]
    fn redirect_wrappers_are_unwrapped() {
        let safelink = "https://eur01.safelinks.protection.outlook.com/?url=https%3A%2F%2Fevil.example%2Flogin&data=x";
        assert_eq!(destination(safelink).unwrap().host, "evil.example");
        assert_eq!(destination("https://www.google.com/url?q=https://site.example/a&sa=D").unwrap().host, "site.example");
        assert_eq!(destination("https://l.facebook.com/l.php?u=https%3A%2F%2Fx.example%2F").unwrap().host, "x.example");
        assert_eq!(destination("https://www.google.com/search?q=https://x.example").unwrap().host, "www.google.com");
        assert_eq!(percent_decode("a%2Fb%zz+c%"), "a/b%zz c%");
    }

    #[test]
    fn finds_addresses_in_link_text() {
        assert_eq!(host_in_text("Log in at www.PayPal.com now").as_deref(), Some("www.paypal.com"));
        assert_eq!(host_in_text("https://bank.example/login").as_deref(), Some("bank.example"));
        assert_eq!(host_in_text("(paypal.com)").as_deref(), Some("paypal.com"));
        assert_eq!(host_in_text("report.pdf"), None, "file names are not sites");
        assert_eq!(host_in_text("Click here"), None);
        assert_eq!(host_in_text("v1.2.3"), None);
        assert_eq!(host_in_text("me@paypal.com"), None, "an e-mail address is not a link target");
    }

    #[test]
    fn text_and_target_mismatch_is_flagged_anywhere() {
        let s = browser("https://news.example/article");
        let c = concern(&link("www.paypal.com", "https://paypa1-secure.example/login"), &s).unwrap();
        assert!(c.contains("www.paypal.com") && c.contains("paypa1-secure.example/login"), "{c}");
        assert!(concern(&link("www.paypal.com", "https://www.paypal.com/signin"), &s).is_none());
        assert!(concern(&link("paypal.com", "https://www.paypal.com/"), &s).is_none(), "www. is the same site");
        assert!(concern(&link("Read more", "https://other.example/x"), &s).is_none(), "plain web links are fine");
    }

    #[test]
    fn hidden_site_tricks_are_flagged() {
        let s = browser("https://news.example/");
        assert!(concern(&link("Sign in", "https://paypal.com@evil.example/"), &s).unwrap().contains("@"));
        assert!(concern(&link("Apple", "https://xn--pple-43d.com/"), &s).unwrap().contains("punycode"));
        let brand = concern(&link("Verify", "https://paypal.com.secure-login.example/"), &s).unwrap();
        assert!(brand.contains("\"paypal\"") && brand.contains("secure-login.example"), "{brand}");
        assert!(concern(&link("Stats", "https://google-analytics.com/"), &s).is_none(), "hyphenated names: web is fine");
        let gmail = browser("https://mail.google.com/mail/u/0/");
        assert!(concern(&link("Help", "https://microsoft-verify.top/"), &gmail).unwrap().contains("microsoft"));
        assert!(concern(&link("AWS", "https://aws.amazon.com/"), &s).is_none(), "the brand's own subdomain");
        assert!(concern(&link("Doc", "data:text/html;base64,PHNjcmlwdD4="), &s).is_some());
        assert!(concern(&link("Open", "javascript:void(0)"), &s).is_none(), "page scripts are everyday on the web");
    }

    #[test]
    fn links_in_messages_are_suspicious_unless_familiar() {
        let gmail = browser("https://mail.google.com/mail/u/0/#inbox/abc");
        assert!(in_messages(&gmail));
        let c = concern(&link("Claim your prize", "https://prize-claim.example/win"), &gmail).unwrap();
        assert!(c.contains("prize-claim.example") && c.contains("doesn't know"), "{c}");
        assert!(concern(&link("bit.ly/abc", "https://bit.ly/abc"), &gmail).unwrap().contains("short link"));
        assert!(concern(&link("Doc", "https://docs.google.com/document/d/1"), &gmail).is_none());
        assert!(concern(&link("Inbox", "https://mail.google.com/mail/u/0/#inbox"), &gmail).is_none(), "the mail UI");
        assert!(concern(&link("Router", "http://192.168.1.1/"), &gmail).unwrap().contains("IP"));
        assert!(concern(&link("x", "javascript:alert(1)"), &gmail).is_some());
        // Outlook Safe Links: judged by the real destination, shown on the card.
        let safelink = "https://eur01.safelinks.protection.outlook.com/?url=https%3A%2F%2Fevil.example%2Fpay";
        let outlook = Scene { process: "OUTLOOK.EXE".into(), ..Default::default() };
        assert!(concern(&link("Pay invoice", safelink), &outlook).unwrap().contains("evil.example/pay"));
        assert!(concern(&link("GitHub", "https://github.com/a/b"), &outlook).is_none());
        // Outside messages, unknown sites are just the web.
        assert!(concern(&link("Claim", "https://prize-claim.example/"), &browser("https://news.example/")).is_none());
    }

    #[test]
    fn only_links_with_targets_are_judged() {
        let s = browser("https://mail.google.com/");
        let mut button = link("www.paypal.com", "https://evil.example/");
        button.role = "button".into();
        assert!(concern(&button, &s).is_none());
        let mut bare = link("www.paypal.com", "");
        bare.value = None;
        assert!(concern(&bare, &s).is_none());
    }

    #[test]
    fn launching_tricky_addresses() {
        assert!(launch_concern("https://google.com@evil.example/").is_some());
        assert!(launch_concern("https://xn--80ak6aa92e.com/").is_some());
        assert!(launch_concern("https://paypal.com.evil.example/").is_some());
        assert!(launch_concern("javascript:alert(1)").is_some());
        assert!(launch_concern("https://www.youtube.com/results?search_query=fox").is_none());
        assert!(launch_concern("https://www.amazon.fr/s?k=fox").is_none());
        assert!(launch_concern("ms-settings:display").is_none());
        assert!(launch_concern("notepad").is_none());
    }
}
