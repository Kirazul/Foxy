//! Checks of the built-in knowledge: every source parses, ids are unique, the size budget holds, and retrieval
//! meets its targets on hand-written query sets:
//! - `data/knowledge_eval.tsv`: the development set, used while tuning;
//! - `data/knowledge_heldout.tsv`: written blind from entry titles by a separate writer; its first measure (top-3
//!   0.75) led to the concept lexicon and the request paraphrases, so it is no longer blind;
//! - `data/knowledge_blind.tsv`: a second blind set by another writer, measured only after all tuning stopped.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::*;

const EVAL: &str = include_str!("../../data/knowledge_eval.tsv");
const HELDOUT: &str = include_str!("../../data/knowledge_heldout.tsv");
const BLIND: &str = include_str!("../../data/knowledge_blind.tsv");
/// The compressed knowledge may grow to this size inside foxy.exe.
const SIZE_BUDGET: usize = 1_500_000;
/// App names an entry may use besides the app and site tips' names.
const OTHER_APPS: &[&str] = &[
    "Windows", "Control Panel", "Run dialog", "Firefox", "Device Manager", "Clock", "Sticky Notes", "OneDrive",
];

/// (accepted ids, language, query); ids "-" = nothing should be suggested.
fn parse(tsv: &str) -> Vec<(Vec<String>, String, String)> {
    tsv.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut p = l.splitn(3, '\t');
            let ids = p.next().unwrap().split('|').map(str::to_string).collect();
            (ids, p.next().unwrap().to_string(), p.next().expect(l).to_string())
        })
        .collect()
}

#[test]
fn every_source_parses_with_unique_ids_and_known_apps() {
    let mut ids = HashSet::new();
    let known: HashSet<&str> = APPS.iter().chain(SITES).map(|a| a.name).chain(OTHER_APPS.iter().copied()).collect();
    let sources = base::sources();
    assert!(sources.len() >= 7, "{} files", sources.len());
    let mut total = 0;
    let mut all = Vec::new();
    for (name, text) in &sources {
        all.extend(base::parse(name, text).unwrap_or_else(|e| panic!("{e}")));
    }
    let (merged, orphans) = base::merge(all);
    assert!(orphans.is_empty(), "alias lines for unknown entries: {orphans:?}");
    {
        for e in merged {
            assert!(ids.insert(e.id.clone()), "duplicate id {}", e.id);
            assert!(known.contains(e.app.as_str()), "{}: unknown app \"{}\"", e.id, e.app);
            assert!(e.source.contains("2026"), "{}: the source needs its check date", e.id);
            assert!(e.render().chars().count() <= 1200, "{} is too long to send", e.id);
            assert!(e.aliases.iter().all(|a| a.chars().count() <= 120), "{}: an alias is too long", e.id);
            total += 1;
        }
    }
    assert_eq!(total, base::entries().len());
    println!("{total} entries in {} files, {} bytes packed", sources.len(), base::packed_size());
    assert!(total >= 700, "{total} entries");
    assert!(base::packed_size() <= SIZE_BUDGET, "{} bytes", base::packed_size());
    // Every ms-settings: URI of Microsoft's list is in some entry (the list is in the settings file's header).
    let settings = sources.iter().find(|(n, _)| n == "settings.txt").unwrap();
    let uris: HashSet<&str> = settings.1.split("ms-settings:").skip(1).map(|r| r.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).next().unwrap_or_default()).collect();
    assert!(uris.len() >= 170, "{} distinct ms-settings pages", uris.len());
}

struct Score {
    n: usize,
    top1: usize,
    top3: usize,
    injected_right: usize,
    negatives: usize,
    negatives_injected: usize,
}

fn score(set: &str, name: &str) -> Score {
    let entries = base::entries();
    let all: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let mut s = Score { n: 0, top1: 0, top3: 0, injected_right: 0, negatives: 0, negatives_injected: 0 };
    let mut per_lang: HashMap<String, (usize, usize)> = HashMap::new();
    for (ids, lang, q) in parse(set) {
        let hits = search_builtin(&q, 3, None);
        if ids == ["-"] {
            s.negatives += 1;
            if hits.first().is_some_and(|h| h.score >= INJECT_MIN) {
                s.negatives_injected += 1;
                println!("  {name}: would inject for a request with no entry: {q} -> {} ({:.2})", hits[0].id, hits[0].score);
            }
            continue;
        }
        for id in &ids {
            assert!(all.contains(id.as_str()), "{name}: unknown id {id} for {q}");
        }
        s.n += 1;
        let pos = hits.iter().position(|h| ids.contains(&h.id));
        let l = per_lang.entry(lang.clone()).or_default();
        l.0 += 1;
        if pos.is_some() {
            s.top3 += 1;
            l.1 += 1;
        }
        if pos == Some(0) {
            s.top1 += 1;
            if hits[0].score >= INJECT_MIN {
                s.injected_right += 1;
            }
        }
        if pos.is_none() {
            let got: Vec<String> = hits.iter().map(|h| format!("{} {:.2}", h.id, h.score)).collect();
            println!("  {name} miss [{lang}] {q} (want {}) got {got:?}", ids.join("|"));
        }
    }
    let f = |x: usize, n: usize| x as f32 / n.max(1) as f32;
    let mut langs: Vec<_> = per_lang.into_iter().collect();
    langs.sort();
    println!(
        "{name}: {} queries, top-1 {:.3}, top-3 {:.3}, injected and right {:.3}; {} negatives, injected {:.3}; per language top-3: {}",
        s.n,
        f(s.top1, s.n),
        f(s.top3, s.n),
        f(s.injected_right, s.n),
        s.negatives,
        f(s.negatives_injected, s.negatives),
        langs.iter().map(|(l, (n, h))| format!("{l} {:.2} ({n})", f(*h, *n))).collect::<Vec<_>>().join(", ")
    );
    s
}

#[test]
fn retrieval_meets_its_targets() {
    // Measured 2026-12-18 (top-3): eval 1.000, heldout 0.925, blind 0.895 (179/200, measured once after tuning
    // stopped: just under the 0.9 goal). The floors guard against regressions.
    let mut failures = Vec::new();
    for (set, name, min_n, floor) in [(EVAL, "eval", 300, 0.97), (HELDOUT, "heldout", 150, 0.9), (BLIND, "blind", 200, 0.88)] {
        let s = score(set, name);
        let top3 = s.top3 as f32 / s.n as f32;
        if s.n < min_n {
            failures.push(format!("{name}: only {} queries", s.n));
        }
        if top3 < floor {
            failures.push(format!("{name}: top-3 {top3:.3} < {floor}"));
        }
        if s.negatives < 20 || s.negatives_injected as f32 / s.negatives as f32 > 0.1 {
            failures.push(format!("{name}: {} of {} unrelated requests would get a suggestion", s.negatives_injected, s.negatives));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn every_language_is_in_the_eval_set() {
    let set = parse(EVAL);
    for lang in ["en", "fr", "de", "es", "ar"] {
        assert!(set.iter().filter(|(ids, l, _)| l == lang && ids != &["-"]).count() >= 45, "{lang}");
    }
}

#[test]
fn queries_take_well_under_five_milliseconds() {
    let set = parse(EVAL);
    let _ = search_builtin("warm up", 3, None);
    let t = Instant::now();
    for (_, _, q) in &set {
        std::hint::black_box(search_builtin(q, 3, None));
    }
    let per = t.elapsed() / set.len() as u32;
    println!("{per:?} per query (debug builds are several times slower than release)");
    assert!(per < Duration::from_millis(5), "{per:?}");
}

#[test]
fn first_turn_only_when_relevant() {
    let msg = first_turn("open bluetooth settings").expect("knowledge for a settings request");
    assert!(msg.contains("ms-settings:bluetooth"), "{msg}");
    assert!(msg.split("\n\n").next().unwrap().lines().count() <= 1 + INJECT_MAX);
    assert!(first_turn("write a haiku about foxes").is_none());
    let tool_out = tool(&json!({ "query": "afficher les fichiers cachés" }), "explorer.exe", None);
    assert!(tool_out.contains("Hidden items"), "{tool_out}");
    assert!(tool(&json!({ "query": "" }), "", None).contains("needs a query"));
}

/// Threshold sweep on the development set only: `cargo test -p foxy-brain sweep -- --ignored --nocapture`.
#[test]
#[ignore]
fn sweep_inject_threshold_on_dev() {
    let mut pos = Vec::new();
    let mut neg = Vec::new();
    for (ids, _, q) in parse(EVAL) {
        let hits = search_builtin(&q, 1, None);
        let top = hits.first().map_or(0.0, |h| h.score);
        if ids == ["-"] {
            neg.push(top);
        } else if hits.first().is_some_and(|h| ids.contains(&h.id)) {
            pos.push(top);
        } else {
            pos.push(-top);
        }
    }
    for t in [0.5, 0.55, 0.58, 0.6, 0.62, 0.64, 0.66, 0.68, 0.7] {
        let right = pos.iter().filter(|s| **s >= t).count() as f32 / pos.len() as f32;
        let wrong = pos.iter().filter(|s| **s <= -t).count() as f32 / pos.len() as f32;
        let n = neg.iter().filter(|s| **s >= t).count() as f32 / neg.len() as f32;
        println!("threshold {t:.2}: right {right:.3}, wrong {wrong:.3}, unrelated {n:.3}");
    }
}

/// How well the live Settings index of this PC finds the page of settings requests (dev set only; needs the
/// live index): `cargo test -p foxy-brain live_settings -- --ignored --nocapture`.
#[test]
#[ignore]
fn live_settings_pages_on_dev() {
    let _ = live::stats(Duration::from_secs(20));
    let entries = base::entries();
    let mut scored = Vec::new();
    let mut neg = Vec::new();
    for (ids, _, q) in parse(EVAL) {
        let top = live::search(&q, 1).into_iter().find(|(_, e)| e.source == "settings");
        if ids == ["-"] {
            neg.push(top.map_or(0.0, |t| t.0));
            continue;
        }
        let Some(want) = entries.iter().find(|e| ids.contains(&e.id) && e.command.starts_with("ms-settings:")) else { continue };
        let pages = |uri: &str| -> Vec<String> {
            include_str!("../../data/settings_uris.tsv")
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .filter(|(u, _)| *u == uri)
                .flat_map(|(_, rest)| rest.split('\t').next().unwrap_or("").split_whitespace().map(String::from).collect::<Vec<_>>())
                .collect()
        };
        let want_pages = pages(want.command.split_whitespace().next().unwrap_or(""));
        let ok = top.as_ref().is_some_and(|(_, e)| !e.link.is_empty() && pages(&e.link).iter().any(|p| want_pages.contains(p)));
        scored.push((top.map_or(0.0, |t| t.0), ok));
    }
    println!("{} settings requests", scored.len());
    for t in [0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0] {
        let above: Vec<_> = scored.iter().filter(|s| s.0 >= t).collect();
        let right = above.iter().filter(|s| s.1).count();
        let n = neg.iter().filter(|s| **s >= t).count();
        println!("live >= {t:.1}: {} shown, {right} on the right page ({:.2}), unrelated {n}/{}", above.len(), right as f32 / above.len().max(1) as f32, neg.len());
    }
}
