//! Trains the learned half of the interjection classifier and writes `src/interrupt.bin`, then weighs it against
//! the rules on the dev sets (never the held-out ones) and prints the best [`interrupt::Blend`].
//! Run: `cargo run --release -p foxy-brain --example train_interrupt`

use foxy_brain::interrupt::{self, Awaiting, Blend, Ctx, learned};

fn main() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |f: &str| std::fs::read_to_string(dir.join("data").join(f)).unwrap_or_else(|_| panic!("data/{f}"));
    let mut rows = learned::parse(&read("interrupt_train.tsv"));
    rows.extend(learned::parse(&read("interrupt_eval.tsv")));
    // The second held-out set, retired after its one measurement (88.8% local, 94.2% with the model check).
    rows.extend(learned::parse(&read("interrupt_heldout2.tsv")));
    // Indirect stops, pauses and replaces in all fourteen languages (written after the third held-out set showed them
    // to be the weak spot; that set is now a dev set below).
    rows.extend(learned::parse(&read("interrupt_train_hard.tsv")));
    // Interleave the labels so plain SGD sees them mixed (deterministic).
    rows.sort_by_key(|(i, _, t)| (fnv(t), i.name()));
    let t = std::time::Instant::now();
    let model = learned::Model::train(&rows);
    let bytes = model.to_bytes();
    std::fs::write(dir.join("src/interrupt.bin"), &bytes).expect("write interrupt.bin");
    println!("{} rows, trained in {:?}, {} KB", rows.len(), t.elapsed(), bytes.len() / 1024);
    let m = learned::Model::from_bytes(&bytes).unwrap();

    let dev: Vec<(&str, String)> = ["interrupt_blind.tsv", "interrupt_blind_external.tsv", "interrupt_heldout.tsv", "interrupt_heldout3.tsv"].iter().map(|f| (*f, read(f))).collect();
    let score = |blend: Blend, model: Option<&learned::Model>, show: bool| -> (usize, usize, usize) {
        let (mut ok, mut n, mut unsure) = (0, 0, 0);
        for (name, tsv) in &dev {
            for l in tsv.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
                let f: Vec<&str> = l.split('\t').collect();
                let awaiting = match f[0] {
                    "approval" => Awaiting::Approval,
                    "question" => Awaiting::Question,
                    _ => Awaiting::Nothing,
                };
                let v = interrupt::classify_with(f[2], &Ctx { goal: learned::goal(f[1]).unwrap(), awaiting }, blend, model);
                n += 1;
                unsure += usize::from(!v.sure);
                if v.intent.name() == f[3].trim() {
                    ok += 1;
                } else if show {
                    println!("  {name}: {:?} \"{}\": expected {}, got {} (sure {})", awaiting, f[2], f[3].trim(), v.intent.name(), v.sure);
                }
            }
        }
        (ok, n, unsure)
    };
    let (ok, n, _) = score(interrupt::BLEND, None, false);
    println!("rules only: {ok}/{n} = {:.1}%", 100.0 * ok as f64 / n as f64);
    let mut best = (0, interrupt::BLEND);
    for cue in [0.0, 0.1, 0.2, 0.3, 0.35, 0.4, 0.5, 0.6, 0.8] {
        for guess in [0.0, 0.05, 0.1, 0.2] {
            let b = Blend { cue, guess, margin: interrupt::BLEND.margin };
            let (ok, _, _) = score(b, Some(&m), false);
            if ok > best.0 {
                best = (ok, b);
            }
        }
    }
    let (ok, n, unsure) = score(best.1, Some(&m), true);
    println!("best blend {:?}: {ok}/{n} = {:.1}%, {unsure} unsure", best.1, 100.0 * ok as f64 / n as f64);
    let (ok, n, unsure) = score(interrupt::BLEND, Some(&m), false);
    println!("shipped blend {:?}: {ok}/{n} = {:.1}%, {unsure} unsure", interrupt::BLEND, 100.0 * ok as f64 / n as f64);
}

fn fnv(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}
