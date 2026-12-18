//! Development aid: opens a page in Foxy's browser (a scratch profile via FOXY_BROWSER_PROFILE) and prints the
//! snapshot the model would read, with timings. `cargo run -p foxy-web --example web_try -- <url> [budget]`
use foxy_core::Scene;
fn main() -> anyhow::Result<()> {
    let url = std::env::args().nth(1).unwrap_or("about:blank".into());
    let budget: usize = std::env::args().nth(2).and_then(|b| b.parse().ok()).unwrap_or(140);
    let b = foxy_web::Browser::attach_or_launch(true)?;
    println!("attach {} ms (launched {})", b.attach_ms, b.launched);
    let tab = b.tabs()?.into_iter().next().map(|t| t.0).unwrap_or_else(|| b.new_tab("about:blank").unwrap());
    let mut p = foxy_web::Page::attach(b.cdp.clone(), &tab)?;
    println!("{}", p.navigate(&url)?);
    for _ in 0..3 {
        let s = p.snapshot(budget)?;
        println!("snapshot {} ms, {} bytes, {} lines, above {} below {}", s.ms, s.bytes, s.nodes.len(), s.above, s.below);
    }
    let s = p.last.clone().unwrap();
    let scene = Scene { window_title: s.title.clone(), process: "msedge.exe".into(), elements: s.elements((0, 0), 1.0), above: s.above, below: s.below, ..Default::default() };
    let text = scene.to_text();
    println!("{text}\n({} chars)", text.len());
    if std::env::var("KEEP").is_err() { b.quit(); }
    Ok(())
}
