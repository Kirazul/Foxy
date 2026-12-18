//! Benchmark of Foxy's web engine (the numbers in the report): cold start/attach, navigate-to-ready, snapshot
//! latency (p50/p95), click and type until verified, snapshot size, and this process's memory and CPU while idle.
//! `cargo run -p foxy-web --example web_bench --release -- <out dir> <url>...` with FOXY_BROWSER_PROFILE set to a
//! fresh scratch folder. Snapshots are written to <out dir>/foxy-<n>.txt for token counting.
use std::time::{Duration, Instant};

fn pct(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 - 1.0) * q).round() as usize]
}

fn scene_text(s: &foxy_web::Snapshot) -> String {
    let scene = foxy_core::Scene { window_title: s.title.clone(), process: "msedge.exe".into(), elements: s.elements((0, 0), 1.0), above: s.above, below: s.below, ..Default::default() };
    // The model also gets the screen size / cursor line and the window list; only the page part is compared.
    scene.to_text().lines().skip(2).collect::<Vec<_>>().join("\n")
}

fn mem_cpu() -> (f64, f64) {
    let pid = std::process::id();
    let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &format!("$p=Get-Process -Id {pid}; '{{0}} {{1}}' -f $p.WorkingSet64,$p.TotalProcessorTime.TotalMilliseconds")]).output().ok();
    let s = out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let mut it = s.split_whitespace().map(|x| x.replace(',', ".").parse::<f64>().unwrap_or(0.0));
    (it.next().unwrap_or(0.0) / 1048576.0, it.next().unwrap_or(0.0))
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = std::path::PathBuf::from(&args[0]);
    let t = Instant::now();
    let b = foxy_web::Browser::attach_or_launch(true)?;
    let tab = b.tabs()?.into_iter().next().map(|t| t.0).unwrap();
    let mut p = foxy_web::Page::attach(b.cdp.clone(), &tab)?;
    println!("cold start+attach: {} ms (launched {})", t.elapsed().as_millis(), b.launched);
    let t = Instant::now();
    let b2 = foxy_web::Browser::attach_or_launch(true)?;
    let p2 = foxy_web::Page::attach(b2.cdp.clone(), &tab)?;
    println!("warm attach (browser already running): {} ms", t.elapsed().as_millis());
    p2.detach();
    drop(p2);
    for (i, url) in args[1..].iter().enumerate() {
        let t = Instant::now();
        p.navigate(url)?;
        let nav = t.elapsed().as_secs_f64() * 1000.0;
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..20 {
            let t = Instant::now();
            let s = p.snapshot(foxy_web::page::DEFAULT_BUDGET)?;
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            bytes = s.bytes;
        }
        let s = p.last.clone().unwrap();
        let text = scene_text(&s);
        std::fs::write(out.join(format!("foxy-{i}.txt")), &text)?;
        let mut cached = Vec::new();
        for _ in 0..20 {
            let t = Instant::now();
            p.look(foxy_web::page::DEFAULT_BUDGET)?;
            cached.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        println!(
            "{url}: navigate-to-ready {nav:.0} ms | snapshot p50 {:.1} ms p95 {:.1} ms ({} lines, {} chars, {} KB from the browser) | unchanged-page look p50 {:.2} ms",
            pct(&mut times.clone(), 0.5),
            pct(&mut times, 0.95),
            s.nodes.len(),
            text.len(),
            bytes / 1024,
            pct(&mut cached, 0.5)
        );
        // Click and type until verified, on the form page.
        if url.contains("form") {
            let find = |p: &foxy_web::Page, name: &str| p.last.as_ref().unwrap().nodes.iter().find(|(_, n)| n.name == name && n.role != "text").map(|(i, _)| *i).unwrap();
            let mut clicks = Vec::new();
            let mut types = Vec::new();
            for k in 0..10 {
                let id = find(&p, "Send me the newsletter");
                let t = Instant::now();
                let (r, _) = p.click(id, "left", 1, 0, foxy_web::page::DEFAULT_BUDGET)?;
                clicks.push(t.elapsed().as_secs_f64() * 1000.0);
                assert!(r.contains("verified"), "{r}");
                let id = find(&p, "First name *");
                p.set_value(id, "", foxy_web::page::DEFAULT_BUDGET)?;
                let t = Instant::now();
                let r = p.type_text(Some(id), &format!("Kira {k}"), false, false, foxy_web::page::DEFAULT_BUDGET)?;
                types.push(t.elapsed().as_secs_f64() * 1000.0);
                assert!(r.contains("verified"), "{r}");
            }
            println!("  click until verified (with the diff): p50 {:.1} ms p95 {:.1} ms", pct(&mut clicks.clone(), 0.5), pct(&mut clicks, 0.95));
            println!("  type 6 chars until verified (read back): p50 {:.1} ms p95 {:.1} ms", pct(&mut types.clone(), 0.5), pct(&mut types, 0.95));
        }
    }
    let (m0, c0) = mem_cpu();
    std::thread::sleep(Duration::from_secs(10));
    let (m1, c1) = mem_cpu();
    println!("this process idle (connected): {m1:.1} MB working set, {:.2}% CPU over 10 s", (c1 - c0) / 10_000.0 * 100.0);
    let _ = m0;
    b.quit();
    Ok(())
}
