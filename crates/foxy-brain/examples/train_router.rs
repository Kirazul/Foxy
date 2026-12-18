//! Trains Foxy's local decision model and writes `src/router.bin`.
//! Run: `cargo run --release -p foxy-brain --example train_router`
//! (After changing scripts/router_data.py, run `python scripts/router_data.py` first.)

use foxy_brain::router::{self, train};

fn main() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let data = std::fs::read_to_string(dir.join("data/router_train.tsv")).expect("data/router_train.tsv");
    let examples = train::parse(&data);
    let t = std::time::Instant::now();
    let model = train::train(&examples);
    let bytes = model.to_bytes();
    std::fs::write(dir.join("src/router.bin"), &bytes).expect("write router.bin");
    println!("{} examples, trained in {:?}, {} KB", examples.len(), t.elapsed(), bytes.len() / 1024);
    let eval = train::parse(&std::fs::read_to_string(dir.join("data/router_eval.tsv")).unwrap());
    let m = router::Model::from_bytes(&bytes).unwrap();
    let ok = eval.iter().filter(|(r, _, t)| router::ROUTES[argmax(&m.route(&router::features(t)))] == *r).count();
    println!("eval route accuracy {}/{} = {:.3}", ok, eval.len(), ok as f32 / eval.len() as f32);
}

fn argmax(p: &[f32]) -> usize {
    p.iter().enumerate().fold(0, |b, (i, x)| if *x > p[b] { i } else { b })
}
