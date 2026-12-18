//! The typing torture page (crates/foxy-brain/examples/torture.html) through Foxy's own browser: every field, the
//! texts that broke before, Enter to submit; checks what each field really holds (in the page) and how many
//! submits the page saw. `cargo run -p foxy-web --example web_torture --release` (FOXY_BROWSER_PROFILE: a scratch
//! profile; the page is written to the temp folder and deleted after).
use std::time::Instant;

const LONG: &str = "The quick brown fox jumps over the lazy dog while Foxy types every letter exactly once. ";

fn texts() -> Vec<(&'static str, String)> {
    vec![
        ("simple", "hello world".into()),
        ("accents", "café crème à l'été, Noël, ça va, où, ÉÈÊ".into()),
        ("azerty", "@ # { } [ ] \\ | ~ ^ ` €".into()),
        ("emoji", "Foxy 🦊 draws ✏️ ok 👍🏽".into()),
        ("literal-backslash-n", "a\\nb then c\\td".into()),
        ("long", LONG.repeat(7).trim_end().to_string()),
    ]
}

/// (field, text set, text, submit, what the field must hold, (title counter, expected submits)).
type Case = (&'static str, &'static str, String, bool, String, Option<(&'static str, u32)>);

fn title_count(title: &str, key: &str) -> u32 {
    title.split('|').map(str::trim).find_map(|p| p.strip_prefix(key).and_then(|n| n.trim().chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok())).unwrap_or(0)
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").trim_end_matches('\n').to_string()
}

fn main() -> anyhow::Result<()> {
    let page_file = std::env::temp_dir().join(format!("foxy-web-torture-{}.html", std::process::id()));
    std::fs::write(&page_file, include_str!("../../foxy-brain/examples/torture.html"))?;
    let url = format!("file:///{}", page_file.to_string_lossy().replace('\\', "/"));
    let b = foxy_web::Browser::attach_or_launch(true)?;
    let tab = b.tabs()?.into_iter().next().map(|t| t.0).unwrap_or_else(|| b.new_tab("about:blank").unwrap());
    let mut p = foxy_web::Page::attach(b.cdp.clone(), &tab)?;
    p.navigate(&url)?;
    let mut cases: Vec<Case> = Vec::new();
    for field in ["Plain input", "Search box", "Controlled", "Frame input", "Text area", "Rich editor"] {
        for (name, text) in texts() {
            cases.push((field, name, text.clone(), false, text, None));
        }
    }
    for field in ["Text area", "Rich editor", "Chat box"] {
        let t = "line one\nline two\nline three".to_string();
        cases.push((field, "multi-line", t.clone(), false, t, Some(("chat", 0))));
    }
    cases.push(("Text area", "tab", "col1\tcol2".into(), false, "col1\tcol2".into(), None));
    cases.push(("Phone", "mask", "0612345678".into(), false, "06 12 34 56 78".into(), None));
    cases.push(("Search box", "submit", "search me".into(), true, "search me".into(), Some(("search", 1))));
    cases.push(("Plain input", "trailing-newline", "go".into(), true, "go".into(), Some(("plain", 1))));
    cases.push(("Chat box", "multi-line+submit", "first line\nsecond line".into(), true, "first line\nsecond line".into(), Some(("chat", 1))));
    let (mut pass, mut times) = (0, Vec::new());
    let mut fails = Vec::new();
    for (field, name, text, submit, expect, submits) in &cases {
        let s = p.snapshot(400)?;
        let clear = s.nodes.iter().find(|(_, n)| n.name == "Clear all").map(|(i, _)| *i).expect("clear button");
        p.click(clear, "left", 1, 0, 400)?;
        let s = p.snapshot(400)?;
        let Some(id) = s.nodes.iter().find(|(_, n)| n.name == *field && n.role != "text").map(|(i, _)| *i) else {
            println!("FAIL {field} not found");
            fails.push(format!("{field}: not found"));
            continue;
        };
        let t = Instant::now();
        let r = p.type_text(Some(id), text, *submit, false, 400);
        let ms = t.elapsed().as_millis();
        times.push(ms);
        // The page's own truth: the field's value, the editors' innerText.
        let now = p.field_text(id).unwrap_or_default();
        let title = p.snapshot(400)?.title;
        let mut problems = Vec::new();
        if norm(&now) != norm(expect) {
            problems.push(format!("field holds {:?}, expected {:?}", now.chars().take(60).collect::<String>(), expect.chars().take(60).collect::<String>()));
        }
        if let Some((key, want)) = submits {
            let got = title_count(&title, key);
            if got != *want {
                problems.push(format!("{key} submits {got}, expected {want}"));
            }
        }
        if let Err(e) = &r {
            problems.push(format!("error: {e:#}"));
        }
        let ok = problems.is_empty();
        pass += ok as usize;
        println!("  {} {:<13} {:<20} {:>5} ms  {}", if ok { "PASS" } else { "FAIL" }, field, name, ms, if ok { r.unwrap_or_default().chars().take(90).collect::<String>() } else { problems.join("; ") });
        if !ok {
            fails.push(format!("{field}/{name}: {}", problems.join("; ")));
        }
    }
    times.sort();
    let pct = |q: f64| times.get(((times.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0);
    println!("ALL: {pass}/{} pass | type_text until verified: median {} ms, p95 {} ms, max {} ms", cases.len(), pct(0.5), pct(0.95), pct(1.0));
    if std::env::var("KEEP").is_err() {
        b.quit();
    }
    let _ = std::fs::remove_file(&page_file);
    Ok(())
}
