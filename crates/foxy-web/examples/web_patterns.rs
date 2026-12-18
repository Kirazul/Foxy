//! Modern-web pattern check of Foxy's own browser route (DevTools): infinite scroll, "load more", a virtualized
//! list, single-page-app routes, spinners and skeletons, shadow DOM, a cross-origin iframe, a modal and a toast,
//! a cookie banner, a fixed header over the target, a hover-only menu, a custom combobox and date picker, a rich
//! editor, a canvas app, drag and drop (native and pointer), a file input, a CAPTCHA and a sign-in wall.
//! Each pattern is a page of `pages/patterns.html` served here on two origins (127.0.0.1 and localhost, for the
//! cross-origin iframe); each check uses only what the model's tools do, and prints pass/fail and its time.
//!
//! `cargo run -p foxy-web --example web_patterns --release` with FOXY_BROWSER_PROFILE set to a scratch folder
//! (deleted by you afterwards). `-- serve` only serves the pages (for checking another browser by hand).
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_web::Page;
use foxy_web::page::DEFAULT_BUDGET as B;

const PAGE: &str = include_str!("../pages/patterns.html");

fn serve(listener: TcpListener) {
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let _ = answer(s);
            });
        }
    });
}

fn answer(mut s: TcpStream) -> Result<()> {
    let mut line = String::new();
    let mut r = BufReader::new(s.try_clone()?);
    r.read_line(&mut line)?;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? <= 2 {
            break;
        }
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/");
    let (kind, body) = if let Some(ms) = path.strip_prefix("/slow?ms=") {
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap_or(100)));
        ("text/plain", "ok".to_string())
    } else if path.starts_with("/patterns.html") {
        ("text/html; charset=utf-8", PAGE.to_string())
    } else {
        ("text/plain", String::new())
    };
    write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len())?;
    Ok(())
}

fn id(p: &Page, role: Option<&str>, name: &str) -> Result<u32> {
    let s = p.last.as_ref().ok_or_else(|| anyhow!("no snapshot"))?;
    s.nodes
        .iter()
        .find(|(_, n)| role.is_none_or(|r| n.role == r) && n.name == name)
        .or_else(|| s.nodes.iter().find(|(_, n)| role.is_none_or(|r| n.role == r) && n.name.contains(name)))
        .map(|(i, _)| *i)
        .ok_or_else(|| anyhow!("no {} \"{name}\" in the snapshot", role.unwrap_or("element")))
}

fn shows(p: &mut Page, text: &str) -> Result<bool> {
    let s = p.look(B)?;
    Ok(s.all_text.contains(text) || s.nodes.iter().any(|(_, n)| n.name.contains(text) || n.value.as_deref().is_some_and(|v| v.contains(text))))
}

fn need(ok: bool, what: &str) -> Result<()> {
    if ok { Ok(()) } else { bail!("{what}") }
}

fn note(p: &Page, word: &str) -> bool {
    p.last.as_ref().is_some_and(|s| s.notes.iter().any(|n| n.contains(word)))
}

fn check(p: &mut Page, base: &str, name: &str) -> Result<String> {
    let t = Instant::now();
    let nav = p.navigate(&format!("{base}/patterns.html?p={name}"))?;
    if std::env::var("PAT_DEBUG").is_ok() {
        println!("     navigate {} ms", t.elapsed().as_millis());
    }
    p.snapshot(B)?;
    match name {
        "infinite" => p.find_text("Item 87 of the feed", B),
        "loadmore" => {
            let r = p.find_text("Result 45", B)?;
            need(r.contains("load more"), &r)?;
            Ok(r)
        }
        "virtual" => {
            need(note(p, "virtualized"), "no virtualized-list note")?;
            let r = p.find_text("Customer 640", B)?;
            need(shows(p, "Customer 640")?, "row not in the snapshot")?;
            Ok(r)
        }
        "spa" => {
            let (r, _) = p.click(id(p, Some("link"), "Orders")?, "left", 1, 0, B)?;
            need(r.contains("without reloading"), &r)?;
            need(shows(p, "Order #1042")?, "the orders' data was not there right after the click")?;
            Ok(r)
        }
        "skeleton" => {
            need(shows(p, "Report ready")?, &format!("still loading after navigate: {nav}"))?;
            Ok(nav)
        }
        "shadow" => {
            p.type_text(Some(id(p, Some("edit"), "Your name")?), "Ada", false, false, B)?;
            let (r, _) = p.click(id(p, Some("button"), "Greet")?, "left", 1, 0, B)?;
            need(shows(p, "Hello Ada")?, &r)?;
            Ok(r)
        }
        "iframe" => {
            p.type_text(Some(id(p, Some("edit"), "Card holder")?), "Kira", false, false, B)?;
            let (r, _) = p.click(id(p, Some("button"), "Save holder")?, "left", 1, 0, B)?;
            need(shows(p, "Saved holder Kira")?, &r)?;
            Ok(r)
        }
        "modal" => {
            p.click(id(p, Some("button"), "Delete draft")?, "left", 1, 0, B)?;
            p.look(B)?;
            let (r, _) = p.click(id(p, Some("button"), "Yes, delete it")?, "left", 1, 0, B)?;
            need(shows(p, "Draft deleted")? && shows(p, "Undo available")?, &r)?;
            Ok(r)
        }
        "cookies" => {
            need(nav.contains("declined"), &nav)?;
            need(shows(p, "Consent: rejected")?, "consent is not 'rejected'")?;
            Ok(nav)
        }
        "sticky" => {
            let (r, _) = p.click(id(p, Some("button"), "Add to wishlist")?, "left", 1, 0, B)?;
            need(shows(p, "Wishlist: 1")?, &r)?;
            Ok(r)
        }
        "hover" => {
            need(id(p, Some("link"), "Laptops").is_err(), "the submenu showed before the hover")?;
            p.hover(id(p, Some("link"), "Products")?, B)?;
            p.look(B)?;
            let (r, _) = p.click(id(p, Some("link"), "Laptops")?, "left", 1, 0, B)?;
            need(shows(p, "Category: laptops")?, &r)?;
            Ok(r)
        }
        "combobox" => {
            let r = p.set_value(id(p, Some("combobox"), "Country")?, "Tunisia", B)?;
            need(r.contains("verified"), &r)?;
            p.click(id(p, Some("edit"), "Delivery date")?, "left", 1, 0, B)?;
            p.look(B)?;
            p.click(id(p, Some("button"), "December 15, 2026")?, "left", 1, 0, B)?;
            let d = p.field_text(id(p, Some("edit"), "Delivery date")?)?;
            need(d == "2026-12-15", &format!("date shows {d:?}"))?;
            Ok(format!("{r}; date {d}"))
        }
        "editor" => {
            let e = id(p, None, "Message body")?;
            let r = p.type_text(Some(e), "Hello\nWorld", false, false, B)?;
            let t = p.field_text(e)?;
            need(t.replace("\n\n", "\n").trim() == "Hello\nWorld", &format!("{r} / holds {t:?}"))?;
            Ok(r)
        }
        "canvas" => {
            need(note(p, "canvas"), "no canvas note")?;
            Ok(p.last.as_ref().map(|s| s.notes.join("; ")).unwrap_or_default())
        }
        "drag" => {
            let r = p.drag(id(p, None, "Write report")?, id(p, None, "Done column")?, B)?;
            need(shows(p, "Done: 1")?, &r)?;
            let r2 = p.drag(id(p, None, "Volume")?, id(p, None, "Volume 75 mark")?, B)?;
            let v = p.look(B)?.all_text.split("Volume: ").nth(1).and_then(|x| x.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u32>().ok()).unwrap_or(0);
            need((70..=80).contains(&v), &format!("{r2} / volume {v}"))?;
            Ok(format!("{r} | {r2}"))
        }
        "file" => {
            let f = std::env::temp_dir().join("foxy-pattern-upload.txt");
            std::fs::write(&f, "hello")?;
            let r = p.upload(id(p, None, "Attachment")?, &[f.to_string_lossy().to_string()]);
            let _ = std::fs::remove_file(&f);
            let r = r?;
            need(shows(p, "Chosen: foxy-pattern-upload.txt")?, &r)?;
            Ok(r)
        }
        "captcha" => {
            need(note(p, "CAPTCHA"), "no CAPTCHA note")?;
            Ok("detected; Foxy hands it to the user".into())
        }
        "login" => {
            need(note(p, "sign-in"), "no sign-in note")?;
            Ok("detected; Foxy hands it to the user".into())
        }
        _ => bail!("unknown pattern"),
    }
}

const PATTERNS: &[&str] = &[
    "infinite", "loadmore", "virtual", "spa", "skeleton", "shadow", "iframe", "modal", "cookies", "sticky", "hover", "combobox", "editor",
    "canvas", "drag", "file", "captcha", "login",
];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let v4 = TcpListener::bind("127.0.0.1:0")?;
    let port = v4.local_addr()?.port();
    if let Ok(v6) = TcpListener::bind(("::1", port)) {
        serve(v6);
    }
    serve(v4);
    let base = format!("http://127.0.0.1:{port}");
    if args.iter().any(|a| a == "serve") {
        println!("serving {base}/patterns.html?p=<pattern> and http://localhost:{port}/… ; patterns: {}", PATTERNS.join(", "));
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    let only: Vec<&str> = args.iter().map(String::as_str).collect();
    let b = foxy_web::Browser::attach_or_launch(true)?;
    let tab = b.tabs()?.into_iter().next().map(|t| t.0).ok_or_else(|| anyhow!("no tab"))?;
    let mut p = Page::attach(b.cdp.clone(), &tab)?;
    let mut passed = 0;
    let list: Vec<&str> = PATTERNS.iter().copied().filter(|x| only.is_empty() || only.contains(x)).collect();
    for name in &list {
        let t = Instant::now();
        let r = check(&mut p, &base, name);
        let ms = t.elapsed().as_millis();
        let notes = p.last.as_ref().map(|s| s.notes.join("; ")).unwrap_or_default();
        match r {
            Ok(r) => {
                passed += 1;
                println!("PASS {name:<9} {ms:>5} ms  {}", r.lines().next().unwrap_or("").chars().take(150).collect::<String>());
            }
            Err(e) => {
                println!("FAIL {name:<9} {ms:>5} ms  {}", format!("{e:#}").lines().next().unwrap_or("").chars().take(220).collect::<String>());
                if std::env::var("PAT_DEBUG").is_ok() {
                    println!("{e:#}");
                    for (i, n) in p.last.iter().flat_map(|s| s.nodes.iter()) {
                        println!("   #{i} {} {:?} {:?}", n.role, n.name, n.value);
                    }
                }
            }
        }
        if !notes.is_empty() {
            println!("     page: {notes}");
        }
    }
    println!("{passed}/{} patterns pass", list.len());
    p.detach();
    b.quit();
    Ok(())
}
