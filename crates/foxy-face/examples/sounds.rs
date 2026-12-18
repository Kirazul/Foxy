//! Write Foxy's sounds as WAV files and (with `play`) play each once:
//! `cargo run -p foxy-face --example sounds -- <dir> [play]`

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::path::PathBuf::from(args.first().map_or("sounds", String::as_str));
    for p in foxy_face::sound::render_all(&dir)? {
        println!("{}", p.display());
    }
    if args.iter().any(|a| a == "play") {
        for cue in foxy_face::sound::Cue::ALL {
            println!("playing {cue:?}");
            foxy_face::sound::play_at(cue, 70);
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
    }
    Ok(())
}
