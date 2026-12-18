//! Packs the knowledge base (`data/kb/*.txt`) into one DEFLATE blob that foxy.exe carries (see `knowledge::base`).

use std::path::Path;

fn main() {
    let dir = Path::new("data/kb");
    println!("cargo:rerun-if-changed=data/kb");
    let mut files: Vec<_> = std::fs::read_dir(dir).expect("data/kb").flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "txt")).collect();
    files.sort();
    let mut all = String::new();
    for path in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(path).expect("knowledge files are UTF-8");
        all.push('\u{1}');
        all.push_str(&path.file_name().unwrap().to_string_lossy());
        all.push('\n');
        all.push_str(&text);
    }
    let packed = miniz_oxide::deflate::compress_to_vec(all.as_bytes(), 10);
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("kb.deflate");
    std::fs::write(out, packed).unwrap();
}
