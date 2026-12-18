//! The wake phrase as the keyword spotter wants it: the model's own sub-word units, found the way sherpa-onnx's
//! `text2token` finds them, with no sentencepiece library.
//!
//! The spotter's "bpe.model" is in fact a sentencepiece *unigram* model (its trainer spec says so): a phrase is cut
//! into the pieces whose log-probabilities add up highest (Viterbi), each word starting with `▁`. Its 497 normal
//! pieces and their scores are embedded here (`kws_vocab.txt`, 9 KB, taken from the model's bpe.model; Apache-2.0
//! like the model), and the result matches `text2token` on every keyword the model ships with (see the tests).

use std::collections::HashMap;
use std::sync::OnceLock;

/// The pieces and their scores, one `piece score` per line.
const VOCAB: &str = include_str!("kws_vocab.txt");
/// The word-start mark.
const SPACE: char = '\u{2581}';

fn vocab() -> &'static HashMap<&'static str, f32> {
    static V: OnceLock<HashMap<&'static str, f32>> = OnceLock::new();
    V.get_or_init(|| {
        VOCAB
            .lines()
            .filter_map(|l| {
                let (p, s) = l.rsplit_once(' ')?;
                Some((p, s.parse().ok()?))
            })
            .collect()
    })
}

/// The default wake phrase.
pub const DEFAULT_PHRASE: &str = "Foxy";
/// Ready-made phrases Settings offers.
pub const PRESETS: [&str; 3] = ["Foxy", "Hey Foxy", "OK Foxy"];
/// The default sensitivity (0–100): the threshold Foxy was tuned at.
pub const DEFAULT_SENSITIVITY: u8 = 50;

/// What is wrong with a phrase, or what to watch out for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// Fine.
    Good,
    /// Nothing typed.
    Empty,
    /// Characters the English model can't hear (digits, accents, other scripts…). Can't be used.
    NotLetters,
    /// More than four words: hard to say the same way every time. Can't be used.
    TooLong,
    /// Very short: the spotter will fire on other words too. Usable, with a warning.
    TooShort,
    /// An everyday word (`the word`): it will be heard in ordinary talk. Usable, with a warning.
    Common(String),
}

impl Check {
    /// The phrase can be saved (perhaps with a warning).
    pub fn usable(&self) -> bool {
        matches!(self, Check::Good | Check::TooShort | Check::Common(_))
    }
}

/// Words people say all the time: a wake phrase made only of them fires in ordinary conversation.
const COMMON: &[&str] = &[
    "a", "an", "and", "the", "i", "you", "it", "is", "to", "of", "in", "on", "yes", "no", "ok", "okay", "hi", "hey",
    "hello", "go", "stop", "play", "open", "close", "start", "please", "thanks", "thank", "what", "how", "why", "so",
    "computer", "music", "help", "now", "right", "well", "oh", "yeah", "good", "fine", "look", "listen", "wait",
    "next", "back", "up", "down", "word", "this", "that", "there", "here", "me", "my", "we", "do", "can",
];

/// The phrase's words, uppercase (the model's alphabet), or None if it has characters the model can't hear.
fn words(phrase: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for w in phrase.split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | '-')) {
        if w.is_empty() {
            continue;
        }
        if !w.chars().all(|c| c.is_ascii_alphabetic() || c == '\'') {
            return None;
        }
        out.push(w.to_ascii_uppercase());
    }
    Some(out)
}

/// Check a phrase before using it.
pub fn check(phrase: &str) -> Check {
    let Some(words) = words(phrase) else { return Check::NotLetters };
    if words.is_empty() {
        return Check::Empty;
    }
    if words.len() > 4 {
        return Check::TooLong;
    }
    let letters: usize = words.iter().map(|w| w.chars().filter(char::is_ascii_alphabetic).count()).sum();
    if letters < 4 || tokens(phrase).map_or(0, |t| t.len()) < 3 {
        return Check::TooShort;
    }
    let common: Vec<&String> = words.iter().filter(|w| COMMON.contains(&w.to_ascii_lowercase().as_str())).collect();
    if common.len() == words.len() {
        return Check::Common(common[0].to_ascii_lowercase());
    }
    Check::Good
}

/// The phrase in the model's pieces (`["▁HE", "Y", "▁F", "O", "X", "Y"]`), or None if it can't be spelled with
/// them (characters outside the model's alphabet, or nothing at all).
pub fn tokens(phrase: &str) -> Option<Vec<&'static str>> {
    let words = words(phrase)?;
    if words.is_empty() {
        return None;
    }
    let text: Vec<char> = words.iter().flat_map(|w| std::iter::once(SPACE).chain(w.chars())).collect();
    viterbi(&text)
}

/// The highest-scoring cut of `text` into pieces of the vocabulary.
fn viterbi(text: &[char]) -> Option<Vec<&'static str>> {
    let v = vocab();
    let n = text.len();
    // best[j]: (score of the best cut of text[..j], where its last piece starts, the piece).
    let mut best: Vec<Option<(f32, usize, &'static str)>> = vec![None; n + 1];
    let mut start_score = vec![f32::NEG_INFINITY; n + 1];
    start_score[0] = 0.0;
    for i in 0..n {
        if start_score[i] == f32::NEG_INFINITY {
            continue;
        }
        let mut piece = String::new();
        for (j, c) in text.iter().enumerate().skip(i).take(24) {
            piece.push(*c);
            if let Some((&p, &s)) = v.get_key_value(piece.as_str()) {
                let score = start_score[i] + s;
                if score > start_score[j + 1] {
                    start_score[j + 1] = score;
                    best[j + 1] = Some((score, i, p));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut j = n;
    while j > 0 {
        let (_, i, p) = best[j]?;
        out.push(p);
        j = i;
    }
    out.reverse();
    Some(out)
}

/// The spotter's threshold for a sensitivity (0–100): 50 is the tuned 0.35; more sensitive means a lower bar.
pub fn threshold(sensitivity: u8) -> f32 {
    0.60 - 0.50 * f32::from(sensitivity.min(100)) / 100.0
}

/// The keyword line sherpa-onnx reads (`▁HE Y ▁F O X Y @HEY_FOXY`), or None if the phrase can't be used.
pub fn keyword_line(phrase: &str) -> Option<String> {
    if !check(phrase).usable() {
        return None;
    }
    let t = tokens(phrase)?;
    let name = words(phrase)?.join("_");
    Some(format!("{} @{name}", t.join(" ")))
}

/// A wake phrase setting (`FOXY_WAKE_PHRASE`) as used: unusable or missing means the default.
pub fn phrase_from(v: Option<&str>) -> String {
    match v.map(str::trim) {
        Some(p) if !p.is_empty() && check(p).usable() => p.split_whitespace().collect::<Vec<_>>().join(" "),
        _ => DEFAULT_PHRASE.to_string(),
    }
}

/// A sensitivity setting (`FOXY_WAKE_SENSITIVITY`, 0–100).
pub fn sensitivity_from(v: Option<&str>) -> u8 {
    v.and_then(|v| v.trim().parse::<u32>().ok()).map_or(DEFAULT_SENSITIVITY, |v| v.min(100) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keywords shipped with the model, as its `text2token` produced them (keywords_raw.txt → keywords.txt).
    #[test]
    fn matches_text2token_on_the_models_own_keywords() {
        for (raw, want) in [
            ("HELLO WORLD", "▁HE LL O ▁WORLD"),
            ("HI GOOGLE", "▁HI ▁GO O G LE"),
            ("HEY SIRI", "▁HE Y ▁S I RI"),
            ("ALEXA", "▁A LE X A"),
            ("LOVE AND PEACE", "▁LOVE ▁AND ▁P E A CE"),
            ("PLAY MUSIC", "▁PLAY ▁MU S IC"),
            ("GO HOME", "▁GO ▁HOME"),
            ("HAPPY NEW YEAR", "▁HA PP Y ▁NEW ▁YEAR"),
            ("MERRY CHRISTMAS", "▁ME R RY ▁ CH R IST MA S"),
        ] {
            assert_eq!(tokens(raw).unwrap().join(" "), want, "{raw}");
        }
    }

    #[test]
    fn foxy_is_spelled_as_before() {
        assert_eq!(keyword_line("Foxy").unwrap(), "▁F O X Y @FOXY");
        assert_eq!(keyword_line("hey foxy").unwrap(), "▁HE Y ▁F O X Y @HEY_FOXY");
        assert_eq!(keyword_line("OK, Foxy!").unwrap(), "▁O K ▁F O X Y @OK_FOXY");
        for p in PRESETS {
            assert_eq!(check(p), Check::Good, "{p}");
        }
    }

    #[test]
    fn phrases_are_checked() {
        assert_eq!(check(""), Check::Empty);
        assert_eq!(check("  "), Check::Empty);
        assert_eq!(check("Füchschen"), Check::NotLetters);
        assert_eq!(check("R2D2"), Check::NotLetters);
        assert_eq!(check("one two three four five"), Check::TooLong);
        assert_eq!(check("Bo"), Check::TooShort);
        assert_eq!(check("hello"), Check::Common("hello".into()));
        assert_eq!(check("ok computer"), Check::Common("ok".into()));
        assert_eq!(check("Jarvis"), Check::Good);
        assert!(check("hello").usable() && !check("R2D2").usable());
        assert_eq!(keyword_line("R2D2"), None);
    }

    #[test]
    fn settings_fall_back_to_the_defaults() {
        assert_eq!(phrase_from(None), "Foxy");
        assert_eq!(phrase_from(Some("  Hey   Foxy ")), "Hey Foxy");
        assert_eq!(phrase_from(Some("R2D2")), "Foxy");
        assert_eq!(sensitivity_from(None), 50);
        assert_eq!(sensitivity_from(Some("80")), 80);
        assert_eq!(sensitivity_from(Some("400")), 100);
        assert!((threshold(50) - 0.35).abs() < 1e-6, "the tuned value");
        assert!(threshold(90) < threshold(10), "more sensitive, lower bar");
    }
}
