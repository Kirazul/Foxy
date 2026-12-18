//! When a hands-free take is over: the user spoke and then paused, said nothing at all, or talked for too long.
//!
//! The pause that ends a take grows with what was said: a short command ("Foxy, stop") ends after [`PAUSE_SHORT`]
//! of silence, a longer request, where people stop to think mid-sentence, after up to [`PAUSE_LONG`].
//!
//! Fed with the microphone level (see [`crate::Meter`]) a few times a second. The noise floor follows the room
//! (it drops at once and rises slowly), and only sound well above it counts as speech, the same rule as the
//! silence trimming of a finished take.

use std::time::Duration;

/// The pause that ends a short command.
pub const PAUSE_SHORT: Duration = Duration::from_millis(900);
/// The pause that ends a long request.
pub const PAUSE_LONG: Duration = Duration::from_millis(1200);
/// With no speech at all after this long, the take is given up.
pub const NOTHING_AFTER: Duration = Duration::from_secs(8);
/// After this much silence a take is transcribed early: if the words read as finished ([`sounds_complete`]),
/// the take ends then, without waiting for the full pause.
pub const EARLY_AFTER: Duration = Duration::from_millis(300);
/// The longest take (the recorder keeps no more than this).
pub const MAX_TAKE: Duration = Duration::from_secs(60);
/// This much voiced sound, in total, counts as "the user spoke" (a cough or a click does not).
const MIN_SPEECH: Duration = Duration::from_millis(300);
/// Absolute floor for "voiced" (about -42 dBFS), as in the silence trimming.
const ABS_THRESHOLD: f32 = 0.008;

/// What the take should do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Keep listening.
    Listening,
    /// The user spoke, then paused: stop and transcribe.
    Done,
    /// Nothing was said: stop and drop the take.
    Nothing,
    /// The take reached [`MAX_TAKE`]: stop and transcribe what there is.
    Full,
}

/// End-of-speech detection for one take.
#[derive(Debug, Default)]
pub struct EndOfSpeech {
    floor: Option<f32>,
    last: Duration,
    speech: Duration,
    last_voiced: Option<Duration>,
}

impl EndOfSpeech {
    pub fn new() -> EndOfSpeech {
        EndOfSpeech::default()
    }

    /// The user spoke (enough voiced sound to be words, not a click).
    pub fn spoke(&self) -> bool {
        self.speech >= MIN_SPEECH
    }

    /// When the last voiced sound was heard (from the take's start).
    pub fn last_voiced(&self) -> Option<Duration> {
        self.last_voiced
    }

    /// How long it has been quiet `at` this time (since the last voiced sound; all of it if none yet).
    pub fn silence(&self, at: Duration) -> Duration {
        at.saturating_sub(self.last_voiced.unwrap_or_default())
    }

    /// The level `level` (0..1 RMS) heard `at` after the take started.
    pub fn update(&mut self, at: Duration, level: f32) -> Verdict {
        let step = at.saturating_sub(self.last);
        self.last = at;
        let floor = match self.floor {
            Some(f) if level < f => level,
            Some(f) => f + (level - f) * 0.02,
            None => level,
        };
        self.floor = Some(floor);
        if level > (floor * 3.0).max(ABS_THRESHOLD) {
            self.speech += step;
            self.last_voiced = Some(at);
        }
        let spoke = self.speech >= MIN_SPEECH;
        if at >= MAX_TAKE {
            return if spoke { Verdict::Full } else { Verdict::Nothing };
        }
        match self.last_voiced {
            Some(t) if spoke && at.saturating_sub(t) >= pause_after(self.speech) => Verdict::Done,
            _ if !spoke && at >= NOTHING_AFTER => Verdict::Nothing,
            _ => Verdict::Listening,
        }
    }
}

/// Pure: the silence that ends a take after `speech` of voiced sound. 0.9 s for a short command, growing by
/// 0.15 s per second of speech to 1.2 s.
pub fn pause_after(speech: Duration) -> Duration {
    let extra = speech.saturating_sub(MIN_SPEECH).as_secs_f64() * 0.15;
    (PAUSE_SHORT + Duration::from_secs_f64(extra)).min(PAUSE_LONG)
}

/// Pure: do these words, transcribed during a pause, read as a finished turn? A sentence that ends with its
/// punctuation and not with a word that needs more ("and", "the", "to", "et", "le", "und", "y", "و"…), or a short
/// command of up to three words. A turn that trails off waits for the full pause.
pub fn sounds_complete(text: &str) -> bool {
    const OPEN_ENDS: &[&str] = &[
        "and", "or", "but", "the", "a", "an", "to", "of", "in", "on", "for", "with", "my", "your", "then", "so", "because",
        "is", "are", "et", "ou", "mais", "le", "la", "les", "un", "une", "de", "du", "des", "à", "au", "pour", "avec",
        "mon", "ma", "mes", "puis", "und", "oder", "aber", "der", "die", "das", "ein", "eine", "zu", "mit", "für",
        "dann", "y", "o", "pero", "el", "los", "las", "una", "con", "para", "mi", "luego", "و", "أو", "في", "على",
        "من", "إلى", "ثم", "لكن", "uh", "um", "euh", "äh", "eh",
    ];
    let t = text.trim();
    let words: Vec<String> = t
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let Some(last) = words.last() else { return false };
    if OPEN_ENDS.contains(&last.as_str()) || t.ends_with(',') || t.ends_with("...") || t.ends_with('…') {
        return false;
    }
    words.len() <= 3 || t.ends_with(['.', '!', '?', '؟', '。', '！', '？'])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `levels` at 100 ms steps from `from` ms; return the verdicts.
    fn feed(e: &mut EndOfSpeech, from: u64, levels: &[f32]) -> Vec<Verdict> {
        levels.iter().enumerate().map(|(i, &l)| e.update(Duration::from_millis(from + 100 * i as u64), l)).collect()
    }

    #[test]
    fn speech_then_a_pause_ends_the_take() {
        let mut e = EndOfSpeech::new();
        assert!(feed(&mut e, 0, &[0.002; 10]).iter().all(|v| *v == Verdict::Listening), "a quiet room is not speech");
        assert!(feed(&mut e, 1000, &[0.08; 15]).iter().all(|v| *v == Verdict::Listening));
        let after = feed(&mut e, 2500, &[0.002; 25]);
        let done = after.iter().position(|v| *v == Verdict::Done).expect("the pause ends it");
        assert_eq!(done, 10, "1.5 s of speech: 1.1 s after the last word (at 2.4 s)");
    }

    #[test]
    fn a_short_command_ends_fast() {
        let mut e = EndOfSpeech::new();
        feed(&mut e, 0, &[0.002; 3]);
        assert!(feed(&mut e, 300, &[0.1; 5]).iter().all(|v| *v == Verdict::Listening), "\"stop\"");
        let after = feed(&mut e, 800, &[0.002; 15]);
        assert_eq!(after.iter().position(|v| *v == Verdict::Done), Some(9), "0.9 s after the word");
    }

    #[test]
    fn finished_turns_end_early_and_trailing_ones_wait() {
        for t in ["Stop.", "wait", "Open Spotify.", "Use Firefox instead.", "Mets plutôt du bleu.", "Warte kurz", "¿Qué hora es?", "توقف"] {
            assert!(sounds_complete(t), "{t}");
        }
        for t in ["Open Spotify and", "Then go to the", "Ouvre le", "Can you, uh", "Send it to my,", "", "and then...", "Öffne die"] {
            assert!(!sounds_complete(t), "{t}");
        }
    }

    #[test]
    fn the_pause_grows_with_the_request() {
        assert_eq!(pause_after(Duration::from_millis(300)), PAUSE_SHORT);
        assert_eq!(pause_after(Duration::from_millis(1300)), Duration::from_millis(1050));
        assert_eq!(pause_after(Duration::from_secs(10)), PAUSE_LONG);
    }

    #[test]
    fn short_pauses_between_words_keep_listening() {
        let mut e = EndOfSpeech::new();
        feed(&mut e, 0, &[0.003; 5]);
        for k in 0..6 {
            // Half a second of words, then a natural 0.8 s breath.
            let start = 500 + k * 1300;
            assert!(feed(&mut e, start, &[0.1; 5]).iter().all(|v| *v == Verdict::Listening));
            assert!(feed(&mut e, start + 500, &[0.003; 8]).iter().all(|v| *v == Verdict::Listening), "pause {k}");
        }
    }

    #[test]
    fn nothing_said_gives_up_and_a_click_is_not_speech() {
        let mut e = EndOfSpeech::new();
        let mut levels = vec![0.003; 100];
        levels[20] = 0.3; // one click
        let v = feed(&mut e, 0, &levels);
        assert_eq!(v.iter().position(|v| *v == Verdict::Nothing), Some(80), "8 s of nothing");
    }

    #[test]
    fn a_long_take_is_cut_at_the_limit() {
        let mut e = EndOfSpeech::new();
        // Non-stop talking: syllables and the short dips between them.
        let talk: Vec<f32> = (0..601).map(|i| if i % 2 == 0 { 0.1 } else { 0.01 }).collect();
        let v = feed(&mut e, 0, &talk);
        assert_eq!(v[599], Verdict::Listening);
        assert_eq!(v[600], Verdict::Full);
    }

    #[test]
    fn loud_rooms_raise_the_floor() {
        let mut e = EndOfSpeech::new();
        // A steady fan at 0.03 is louder than the absolute threshold but is not speech.
        let v = feed(&mut e, 0, &[0.03; 90]);
        assert_eq!(v.last(), Some(&Verdict::Nothing));
    }
}
