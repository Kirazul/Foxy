//! When a hands-free take is over: the user spoke and then paused, said nothing at all, or talked for too long.
//!
//! Fed with the microphone level (see [`crate::Meter`]) a few times a second. The noise floor follows the room
//! (it drops at once and rises slowly), and only sound well above it counts as speech, the same rule as the
//! silence trimming of a finished take.

use std::time::Duration;

/// A pause this long after speech ends the take.
pub const PAUSE: Duration = Duration::from_millis(2000);
/// With no speech at all after this long, the take is given up.
pub const NOTHING_AFTER: Duration = Duration::from_secs(8);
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
            Some(t) if spoke && at.saturating_sub(t) >= PAUSE => Verdict::Done,
            _ if !spoke && at >= NOTHING_AFTER => Verdict::Nothing,
            _ => Verdict::Listening,
        }
    }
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
        assert!((18..=21).contains(&done), "about 2 s after the last word, got {done}");
    }

    #[test]
    fn short_pauses_between_words_keep_listening() {
        let mut e = EndOfSpeech::new();
        feed(&mut e, 0, &[0.003; 5]);
        for k in 0..6 {
            let start = 500 + k * 1500;
            assert!(feed(&mut e, start, &[0.1; 5]).iter().all(|v| *v == Verdict::Listening));
            assert!(feed(&mut e, start + 500, &[0.003; 10]).iter().all(|v| *v == Verdict::Listening));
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
