//! Reads the menu atlas of a window whose process name contains the argument:
//! `cargo run -p foxy-eyes --example atlas -- winrar`
fn main() -> anyhow::Result<()> {
    let want = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    let w = foxy_eyes::list_windows().into_iter().find(|w| w.process.to_lowercase().contains(&want)).ok_or_else(|| anyhow::anyhow!("no window of {want}"))?;
    let eyes = foxy_eyes::Eyes::new()?;
    let t = std::time::Instant::now();
    let atlas = eyes.menu_atlas(w.hwnd, std::time::Duration::from_millis(1500))?;
    println!("{} commands in {} ms from \"{}\" ({})", atlas.len(), t.elapsed().as_millis(), w.title, foxy_eyes::process_path(w.hwnd));
    for c in atlas.iter().take(60) {
        println!("  {} [{}] [{}]", c.path, c.accelerator, c.access_key);
    }
    Ok(())
}
