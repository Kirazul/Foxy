use super::*;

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
            let goal = learned::goal(f[1]).expect("goal");
            Case { awaiting, goal, text: f[2].to_string(), expected: f[3].trim().to_string() }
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
    // No cue word, but the learned model knows an unrelated request when it sees one.
    let v = classify("open the calculator", &run);
    assert_eq!(v.intent, Intent::Queue);
    // The rules guess (no cue), the model has the last word: sure only when it clearly leads.
    let (r, how) = by_rules("open the calculator", &run);
    assert_eq!((r.intent, how), (Intent::Queue, Rule::Guess));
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

/// The first held-out set (79% for the rules alone). It was measured once, then used to weigh the rules against
/// the learned model, so it is a dev set now; the honest number comes from the second one below.
#[test]
fn the_first_heldout_set_stays_accurate() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_heldout.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (first held-out, now dev): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(n >= 200);
    assert!(acc >= 0.95, "accuracy {:.1}%", 100.0 * acc);
}

#[test]
fn the_learned_model_ships_and_beats_the_rules() {
    assert!(learned::model().is_some(), "interrupt.bin is missing or stale");
    let tsv = include_str!("../../data/interrupt_heldout.tsv");
    let rules: usize = cases(tsv).iter().filter(|c| by_rules(&c.text, &Ctx { goal: c.goal, awaiting: c.awaiting }).0.intent.name() == c.expected).count();
    let (both, _, _) = score(tsv);
    assert!(both > rules, "rules {rules}, with the model {both}");
}

#[test]
fn a_waiting_card_or_question_does_not_swallow_a_stop() {
    let ask = Ctx { goal: "write an email to Sarah", awaiting: Awaiting::Question };
    assert_eq!(classify("never mind abort the task", &ask).intent, Intent::Stop);
    assert_eq!(classify("the one from work", &ask).intent, Intent::Answer);
    let card = Ctx { goal: "rename the files in Downloads", awaiting: Awaiting::Approval };
    assert_eq!(classify("no cancel everything", &card).intent, Intent::Stop);
    assert_eq!(classify("no", &card).intent, Intent::No);
    assert_eq!(classify("yes go ahead", &card).intent, Intent::Yes);
}

#[test]
fn what_the_model_decides_comes_with_the_words_to_act_on() {
    let said = "no leave the files, play some music instead";
    let v = Verdict::new(Intent::Steer, said, false);
    let d = decided(said, v.clone(), Intent::Replace);
    assert_eq!((d.intent, d.text.as_str(), d.sure), (Intent::Replace, "play some music", true));
    assert_eq!(decided(said, v, Intent::Steer), Verdict::new(Intent::Steer, said, true));
    let said = "then open Spotify";
    assert_eq!(decided(said, Verdict::new(Intent::Steer, said, false), Intent::Queue).text, "open Spotify");
}

/// The third held-out set: 500 lines in 14 languages, written from the label definitions only and measured once,
/// after the second round was frozen (rules alone 52.2%, rules and learned model 89.8%, with the model asked where
/// they are unsure 95.6%; the model alone on every line 94.7%). Its misses then led the third round (indirect stops
/// and pauses), so it is a dev set now.
#[test]
fn the_third_heldout_set_stays_accurate() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_heldout3.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (third held-out, dev since round three): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(n >= 500);
    assert!(acc >= 0.95, "accuracy {:.1}%", 100.0 * acc);
}

/// The fourth held-out set, written like the third and measured once after the third round (rules alone 49.8%, rules
/// and learned model 88.6%, the model asked on everything but plain commands 96.4%). The floor only catches a
/// regression of the local verdict, which is the fallback when the model can't answer in time.
#[test]
fn the_fourth_heldout_set_is_reported() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_heldout4.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (fourth held-out): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(n >= 500);
    assert!(acc >= 0.87, "held-out accuracy {:.1}%", 100.0 * acc);
}

/// The fifth held-out set, written like the others after the third round and measured once, with the policy chosen
/// on the fourth (rules alone 53.8%, rules and learned model 91.4%, the model asked on everything but plain commands
/// 97.8%, only where the local verdict is unsure 97.0%). The floor only catches a regression of the local verdict.
#[test]
fn the_fifth_heldout_set_is_reported() {
    let (ok, n, misses) = score(include_str!("../../data/interrupt_heldout5.tsv"));
    let acc = ok as f64 / n as f64;
    println!("interjections (fifth held-out): {ok}/{n} = {:.1}%\n{}", 100.0 * acc, misses.join("\n"));
    assert!(n >= 500);
    assert!(acc >= 0.90, "held-out accuracy {:.1}%", 100.0 * acc);
}
