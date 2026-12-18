//! The learned half of the interjection classifier: one 8-bit linear model over the same hashed word, word-pair
//! and character n-gram features as [`crate::router`], plus what the rules see (a stop word at the start, a
//! "then…" cue, a verb that asks for something, words shared with the task). The rules know exact phrases; the
//! model knows how people talk around them ("um no no stop stop dont rename anything", "pausier bitte kurz",
//! "ألغيها نهائياً"), in every language Foxy speaks.
//!
//! Trained offline on `data/interrupt_train.tsv` (written per language from the label definitions) and the dev
//! set, shipped inside foxy.exe as `interrupt.bin`. Retrain with
//! `cargo run --release -p foxy-brain --example train_interrupt`.

use std::sync::OnceLock;

use super::*;
use crate::router::{DIMS, fnv, softmax};

/// The classes, in the model's order.
pub const LABELS: [Intent; 8] =
    [Intent::Stop, Intent::Pause, Intent::Resume, Intent::Steer, Intent::Queue, Intent::Replace, Intent::Side(Side::Other), Intent::Noise];

/// The tasks the training data is written against (`g1`…`g10`).
pub const GOALS: [(&str, &str); 10] = [
    ("g1", "write an email to Sarah about the meeting"),
    ("g2", "open Notepad and write a shopping list"),
    ("g3", "find cheap flights to Paris"),
    ("g4", "rename the files in Downloads"),
    ("g5", "make the title bold in Word"),
    ("g6", "play a playlist on Spotify"),
    ("g7", "clean up my desktop icons into folders"),
    ("g8", "fill in the expense report in Excel"),
    ("g9", "install VLC"),
    ("g10", "book a table for two at an Italian restaurant tonight"),
];

pub fn goal(key: &str) -> Option<&'static str> {
    GOALS.iter().find(|(k, _)| *k == key).map(|(_, g)| *g)
}

/// The features of `text` said while `goal` runs (sorted, without repeats).
pub fn features(text: &str, goal: &str) -> Vec<usize> {
    let mut f = crate::router::features(text);
    let all = core(toks(text.trim()));
    let ws = words_of(&all);
    let body = words_of(unled(&all));
    let cues: [(&str, &HashSet<Vec<String>>); 14] = [
        ("stop", stop_t()),
        ("pause", pause_t()),
        ("resume", resume_t()),
        ("noise", noise_t()),
        ("steer", steer_t()),
        ("qstart", queue_start()),
        ("qend", queue_end()),
        ("replace", replace_t()),
        ("instead", instead_t()),
        ("insteadw", instead_w()),
        ("launch", launch_t()),
        ("forget", forget_t()),
        ("request", request_q()),
        ("no", no_w()),
    ];
    for (name, table) in cues {
        if starts(table, &body).is_some() {
            f.push(fnv(&["cue", name, "start"]));
        }
        if !ws.is_empty() && ends(table, &ws).is_some() {
            f.push(fnv(&["cue", name, "end"]));
        }
        if contains(table, &ws) {
            f.push(fnv(&["cue", name, "any"]));
        }
        if only(table, &[lead(), edge()], &ws) {
            f.push(fnv(&["cue", name, "only"]));
        }
    }
    if ws.iter().any(|w| is(anaphora_t(), &[w])) {
        f.push(fnv(&["cue", "anaphora"]));
    }
    if !ws.is_empty() && is_question(text, &body) {
        f.push(fnv(&["cue", "question"]));
    }
    if side_of(&body).is_some() {
        f.push(fnv(&["cue", "side"]));
    }
    let g = toks(goal);
    let goal_words = content(&words_of(&g));
    if content(&ws).iter().any(|w| goal_words.contains(w)) {
        f.push(fnv(&["goal", "shared"]));
    }
    if text.contains([',', '.', ';', '،', '，', '、']) {
        f.push(fnv(&["comma"]));
    }
    f.sort_unstable();
    f.dedup();
    f
}

/// One 8-bit linear classifier over [`features`].
pub struct Model {
    w: Vec<i8>,
    b: Vec<f32>,
    scale: f32,
}

const MAGIC: &[u8; 4] = b"FXI1";

impl Model {
    pub fn from_bytes(b: &[u8]) -> Option<Model> {
        if b.len() < 16 || &b[..4] != MAGIC {
            return None;
        }
        let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        let (dims, n) = (u(4), u(8));
        if dims != DIMS || n != LABELS.len() {
            return None;
        }
        let scale = f32::from_le_bytes(b[12..16].try_into().unwrap());
        let w = b.get(16..16 + n * dims)?.iter().map(|&x| x as i8).collect();
        let b = b.get(16 + n * dims..16 + n * dims + 4 * n)?.chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        Some(Model { w, b, scale })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        for v in [DIMS, LABELS.len()] {
            out.extend((v as u32).to_le_bytes());
        }
        out.extend(self.scale.to_le_bytes());
        out.extend(self.w.iter().map(|&x| x as u8));
        for b in &self.b {
            out.extend(b.to_le_bytes());
        }
        out
    }

    /// Probabilities in [`LABELS`] order.
    pub fn probs(&self, f: &[usize]) -> Vec<f32> {
        let norm = 1.0 / (f.len().max(1) as f32).sqrt();
        let s: Vec<f32> = self
            .b
            .iter()
            .enumerate()
            .map(|(k, bias)| {
                let row = &self.w[k * DIMS..(k + 1) * DIMS];
                bias + f.iter().map(|&i| f32::from(row[i])).sum::<f32>() * self.scale * norm
            })
            .collect();
        softmax(&s)
    }

    /// Trains on (intent, goal, text) rows. Deterministic.
    pub fn train(rows: &[(Intent, String, String)]) -> Model {
        let data: Vec<(Vec<usize>, usize)> = rows
            .iter()
            .filter_map(|(i, g, t)| Some((features(t, g), LABELS.iter().position(|l| l.name() == i.name())?)))
            .collect();
        let (w, b) = crate::router::train::sgd(&data, LABELS.len(), 14);
        let (w, scale) = crate::router::train::quantize(&w);
        Model { w, b, scale }
    }
}

/// The shipped model (None before it is first trained).
pub fn model() -> Option<&'static Model> {
    static MODEL: OnceLock<Option<Model>> = OnceLock::new();
    MODEL.get_or_init(|| Model::from_bytes(include_bytes!("../interrupt.bin"))).as_ref()
}

/// Parses training rows: `label<TAB>goal key<TAB>text`, or the eval sets' `context<TAB>goal<TAB>text<TAB>label`
/// (rows the model doesn't decide, like approvals, are skipped).
pub fn parse(tsv: &str) -> Vec<(Intent, String, String)> {
    tsv.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').map(str::trim).collect();
            let (label, key, text) = match f.len() {
                3 => (f[0], f[1], f[2]),
                4 if matches!(f[0], "run" | "paused") => (f[3], f[1], f[2]),
                _ => return None,
            };
            let intent = LABELS.iter().copied().find(|i| i.name() == label)?;
            Some((intent, goal(key)?.to_string(), text.to_string()))
        })
        .collect()
}
