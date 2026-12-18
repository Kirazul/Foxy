use super::*;

const GOALS: &[(&str, &str)] = &[
    ("g1", "write an email to Sarah about the meeting"),
    ("g2", "open Notepad and write a shopping list"),
    ("g3", "find cheap flights to Paris"),
    ("g4", "rename the files in Downloads"),
    ("g5", "make the title bold in Word"),
];

struct Case {
    awaiting: Awaiting,
    goal: &'static str,
    text: String,
    expected: String,
}

fn cases(tsv: &str) -> Vec<Case> {
    tsv.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            assert_eq!(f.len(), 4, "bad line: {l}");
            let awaiting = match f[0] {
                "approval" => Awaiting::Approval,
                "question" => Awaiting::Question,
                _ => Awaiting::Nothing,
            };
            let goal = GOALS.iter().find(|(k, _)| *k == f[1]).expect("goal").1;
            Case { awaiting, goal, text: f[2].to_string(), expected: f[3].to_string() }
        })
        .collect()
}

/// (right, total, the misses as lines).
fn score(tsv: &str) -> (usize, usize, Vec<String>) {
    let all = cases(tsv);
    let mut misses = Vec::new();
    for c in &all {
        let got = classify(&c.text, &Ctx { goal: c.goal, awaiting: c.awaiting });
        if got.intent.name() != c.expected {
            misses.push(format!("{:?} \"{}\": expected {}, got {} ({:?})", c.awaiting, c.text, c.expected, got.intent.name(), got));
        }
    }
    (all.len() - misses.len(), all.len(), misses)
}

#[test]
fn the_dev_set_is_classified_right() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_eval.tsv"));
    println!("interjections (dev): {ok}/{n} = {:.1}%", 100.0 * ok as f64 / n as f64);
    assert!(n >= 200, "at least 200 utterances");
    assert!(misses.is_empty(), "{} misses:\n{}", misses.len(), misses.join("\n"));
}

#[test]
fn the_blind_set_stays_accurate() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_blind.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (blind): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(acc >= 0.9, "blind accuracy {:.1}%:\n{}", 100.0 * acc, misses.join("\n"));
}

#[test]
fn safety_critical_words_are_never_missed() {
    // Whatever Foxy waits for, a stop is a stop and a wait is a wait.
    for awaiting in [Awaiting::Nothing, Awaiting::Approval, Awaiting::Question] {
        for t in ["stop", "Stop!", "arrête", "stopp", "para", "توقف", "cancel"] {
            assert_eq!(classify(t, &Ctx { goal: "x", awaiting }).intent, Intent::Stop, "{t} {awaiting:?}");
        }
        for t in ["wait", "attends", "warte", "espera", "انتظر"] {
            assert_eq!(classify(t, &Ctx { goal: "x", awaiting }).intent, Intent::Pause, "{t} {awaiting:?}");
        }
    }
    // Commands with an object are not stops.
    let run = Ctx { goal: "play music", awaiting: Awaiting::Nothing };
    assert_ne!(classify("stop the music and open Spotify", &run).intent, Intent::Stop);
    assert_ne!(classify("wait for the page to load", &run).intent, Intent::Pause);
}

#[test]
fn new_requests_come_without_their_cue_words() {
    let run = Ctx { goal: "write an email", awaiting: Awaiting::Nothing };
    assert_eq!(classify("forget it and open my calendar instead", &run).text, "open my calendar");
    assert_eq!(classify("Then open Spotify.", &run).text, "open Spotify");
    assert_eq!(classify("open Spotify when you're finished", &run).text, "open Spotify");
    assert_eq!(classify("stop, open Spotify instead", &run).text, "open Spotify");
    assert_eq!(classify("laisse tomber, ouvre Spotify", &run).text, "ouvre Spotify");
    assert_eq!(classify("fais plutôt une liste dans Word", &run).text, "fais plutôt une liste dans Word");
}

#[test]
fn a_queued_request_about_the_task_is_a_steer() {
    let run = Ctx { goal: "write an email", awaiting: Awaiting::Nothing };
    assert_eq!(classify("then send it", &run).intent, Intent::Steer);
    assert_eq!(classify("then open Spotify", &run).intent, Intent::Queue);
}

#[test]
fn rule_verdicts_are_sure_and_guesses_say_so() {
    let run = Ctx { goal: "write an email to Sarah", awaiting: Awaiting::Nothing };
    assert!(classify("stop", &run).sure);
    assert!(classify("actually make it shorter", &run).sure);
    assert!(!classify("open the calculator", &run).sure, "an unrelated request: queue is a guess");
}

#[test]
fn classifying_is_fast() {
    let run = Ctx { goal: "write an email to Sarah about the meeting", awaiting: Awaiting::Nothing };
    let texts = ["stop", "actually, make it shorter", "then open Spotify", "what time is it", "open the calculator", "mm-hmm"];
    let _ = classify("warm up", &run);
    let t = Instant::now();
    for _ in 0..50 {
        for x in texts {
            std::hint::black_box(classify(x, &run));
        }
    }
    let per = t.elapsed() / (50 * texts.len() as u32);
    println!("classify: {per:?} per utterance");
    assert!(per < Duration::from_millis(5), "{per:?}");
}

#[test]
fn an_independently_written_blind_set_stays_accurate() {
    // Written by another agent from the label definitions only, without seeing these rules or the dev set.
    let (ok, n, misses) = score(include_str!("../../data/interrupt_blind_external.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (external blind): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(acc >= 0.8, "external blind accuracy {:.1}%", 100.0 * acc);
}

/// Written by someone who never saw the rules, and measured once, after the rules were done: never tuned on.
/// The number is the honest one; the floor only catches a regression.
#[test]
fn heldout_accuracy_is_reported() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_heldout.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (held out, never tuned on): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(n >= 200);
    assert!(acc >= 0.75, "held-out accuracy {:.1}%", 100.0 * acc);
}
