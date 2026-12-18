//! The wake word: say "Foxy" (or "Foxy, open Spotify") and Foxy starts listening, hands-free.
//!
//! A tiny streaming zipformer (3.3 M parameters, ~5 MB int8, trained on GigaSpeech) runs as sherpa-onnx's keyword
//! spotter on its own microphone stream while the wake word is on. A noise gate keeps it asleep in silence: the
//! model only runs while something louder than the room is heard, so an idle Foxy costs next to no CPU. The same
//! stream also reports the start of speech, so a running task can pause when the user starts talking.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use anyhow::{Result, anyhow};

use crate::fetch::{self, Artifact};
use crate::sherpa::{KwsTuning, Spotter, TransducerFiles};
use crate::{SAMPLE_RATE, capture, keyword, local};

/// The model's folder inside the voice folder (as named in its archive).
const KWS_DIR: &str = "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01";
const ENCODER: &str = "encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx";
const DECODER: &str = "decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx";
const JOINER: &str = "joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx";

/// The keyword spotter (Apache-2.0, from the sherpa-onnx project); only its int8 files are kept.
pub(crate) const MODEL: Artifact = Artifact {
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2",
    sha256: "f170013b4716e41b62b9bfd809687c207cef798ef9bc6534d524e17af9b6561a",
    bytes: 17_626_723,
    keep: &[
        (
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
        ),
        (
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
        ),
        (
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
        ),
        (
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/tokens.txt",
            "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/tokens.txt",
        ),
    ],
};

/// "Foxy" in the model's BPE units (its vocabulary has no `▁FO`, `OX` or `XY`, so this is the only spelling).
const KEYWORDS: &str = "▁F O X Y @FOXY";

/// Tuned on Windows' English and French TTS voices and LibriSpeech clips: with boost 1.0, thresholds from 0.10 to
/// 0.50 caught the same takes with no false alarm ("foxes", "proxy", "Roxy", "focus"…), so the middle of that range
/// leaves room both ways.
const TUNING: KwsTuning = KwsTuning { threshold: 0.35, score: 1.0, trailing_blanks: 1 };

/// Audio kept from before the gate opens (the start of the first word).
const LEAD_MS: usize = 300;
/// The gate stays open this long after the last loud buffer.
const HANG_MS: usize = 1500;
/// Audio handed to a take when it starts (the wake word and anything said right after it).
const PRE_ROLL_MS: usize = 1500;
/// Speech this long (within one open stretch) counts as the user talking (a short "Stop." is about 300 ms of
/// voice; a cough or a click is less, and ends in [`Heard::Quiet`]).
const SPEECH_MS: usize = 300;
/// Quiet this long after a sound that never became speech: it was a cough, a click, a word to someone else.
const QUIET_MS: usize = 300;
/// The quietest level that can open the gate, whatever the room.
const MIN_OPEN: f32 = 0.006;

const fn samples(ms: usize) -> usize {
    SAMPLE_RATE as usize * ms / 1000
}

/// Bytes to download when the wake word model is missing.
pub fn download_size() -> u64 {
    MODEL.bytes
}

/// The folder holding the wake word model, if any (the same places as the speech engine).
pub fn model_folder() -> Option<PathBuf> {
    local::folders().into_iter().find(|d| has_model(d))
}

/// `dir` holds the wake word model.
pub fn has_model(dir: &Path) -> bool {
    fetch::has_files(dir, &MODEL)
}

/// The wake word can run now: the speech engine (its runtime) and the wake word model are both on this PC.
pub fn installed() -> bool {
    local::installed().is_some() && model_folder().is_some()
}

/// Download the wake word model if it is missing (into the download folder). `progress(done, total)`.
pub fn install(progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf> {
    if let Some(dir) = model_folder() {
        return Ok(dir);
    }
    let dir = local::download_folder().ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?;
    fetch::install(&dir, &[&MODEL], progress)?;
    Ok(dir)
}

/// What the microphone heard.
#[derive(Debug)]
pub enum Heard {
    /// "Foxy". Carries the last moments of audio (the wake word and what followed), for the take it starts.
    Wake(Vec<i16>),
    /// Someone started talking. Carries the audio since just before they did.
    Speech(Vec<i16>),
    /// A sound above the room just began (the first buffer of it): a running task holds its next action at once,
    /// in case it is the user starting to talk.
    Onset,
    /// The sound stopped before it became speech ([`QUIET_MS`] of quiet): the hold can go.
    Quiet,
}

/// Decides when the model needs to run: open while the input is louder than the room (and [`HANG_MS`] after).
#[derive(Debug)]
struct Gate {
    floor: f32,
    open: bool,
    quiet: usize,
    voiced: usize,
    spoke: bool,
    /// Quiet came after the opening sound, before it became speech (a [`Step::Hushed`] was reported).
    hushed: bool,
}

/// What one buffer did to the gate.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Closed,
    Opened,
    Open,
    /// Open, and the voiced time just reached [`SPEECH_MS`].
    Speaking,
    /// Open, and quiet for [`QUIET_MS`] before any speech.
    Hushed,
    /// Open and hushed, and loud again.
    Again,
    Shut,
}

impl Gate {
    fn new() -> Gate {
        Gate { floor: f32::MAX, open: false, quiet: 0, voiced: 0, spoke: false, hushed: false }
    }

    /// One buffer of `n` samples at `level` (RMS, 0..1).
    fn step(&mut self, level: f32, n: usize) -> Step {
        // The room's noise floor: falls at once, rises slowly (speech is never mistaken for the room).
        self.floor = if level < self.floor { level } else { self.floor + (level - self.floor) * 0.01 };
        let loud = level > (self.floor * 3.0).max(MIN_OPEN);
        if loud {
            self.quiet = 0;
            self.voiced += n;
        } else {
            self.quiet += n;
        }
        match (self.open, loud) {
            (false, false) => Step::Closed,
            (false, true) => {
                self.open = true;
                self.spoke = false;
                self.hushed = false;
                self.voiced = n;
                Step::Opened
            }
            (true, _) if self.quiet >= samples(HANG_MS) => {
                self.open = false;
                Step::Shut
            }
            (true, _) if !self.spoke && self.voiced >= samples(SPEECH_MS) => {
                self.spoke = true;
                Step::Speaking
            }
            (true, false) if !self.spoke && !self.hushed && self.quiet >= samples(QUIET_MS) => {
                self.hushed = true;
                Step::Hushed
            }
            (true, true) if self.hushed && !self.spoke => {
                self.hushed = false;
                Step::Again
            }
            (true, _) => Step::Open,
        }
    }
}

/// The last few seconds of audio.
struct Ring {
    buf: VecDeque<i16>,
    cap: usize,
}

impl Ring {
    fn new(ms: usize) -> Ring {
        Ring { buf: VecDeque::with_capacity(samples(ms)), cap: samples(ms) }
    }

    fn push(&mut self, chunk: &[i16]) {
        self.buf.extend(chunk);
        let extra = self.buf.len().saturating_sub(self.cap);
        self.buf.drain(..extra);
    }

    /// The last `ms` of audio, oldest first.
    fn last(&self, ms: usize) -> Vec<i16> {
        let n = samples(ms).min(self.buf.len());
        self.buf.range(self.buf.len() - n..).copied().collect()
    }
}

fn to_f32(s: &[i16]) -> Vec<f32> {
    s.iter().map(|&x| f32::from(x) / 32768.0).collect()
}

/// The keyword spotter behind its noise gate: feed it buffers, it says what it heard.
pub struct Detector {
    spotter: Spotter,
    gate: Gate,
    ring: Ring,
    /// Run the model on every buffer, silence included (for measuring the worst case).
    always: bool,
}

impl Detector {
    /// Load the wake word model (and the speech engine's runtime). Fails when either is missing.
    pub fn new() -> Result<Detector> {
        Detector::tuned(TUNING.threshold, TUNING.score)
    }

    /// Listen for `phrase` (see [`keyword::check`]; an unusable one falls back to "Foxy") at `sensitivity` (0–100).
    pub fn for_phrase(phrase: &str, sensitivity: u8) -> Result<Detector> {
        let runtime = local::installed().ok_or_else(|| anyhow!("the offline voice engine is not installed"))?;
        let dir = model_folder().ok_or_else(|| anyhow!("the wake word model is not installed"))?;
        let line = keyword::keyword_line(phrase).unwrap_or_else(|| KEYWORDS.to_string());
        Detector::load(&runtime, &dir, &line, KwsTuning { threshold: keyword::threshold(sensitivity), ..TUNING })
    }

    /// [`Detector::new`] with another threshold and boost (for tuning them).
    #[doc(hidden)]
    pub fn tuned(threshold: f32, score: f32) -> Result<Detector> {
        let runtime = local::installed().ok_or_else(|| anyhow!("the offline voice engine is not installed"))?;
        let dir = model_folder().ok_or_else(|| anyhow!("the wake word model is not installed"))?;
        Detector::load(&runtime, &dir, KEYWORDS, KwsTuning { threshold, score, ..TUNING })
    }

    fn load(runtime: &Path, dir: &Path, keywords: &str, tuning: KwsTuning) -> Result<Detector> {
        let m = dir.join(KWS_DIR);
        let (encoder, decoder, joiner, tokens) = (m.join(ENCODER), m.join(DECODER), m.join(JOINER), m.join("tokens.txt"));
        let files = TransducerFiles { encoder: &encoder, decoder: &decoder, joiner: &joiner, tokens: &tokens };
        let spotter = Spotter::new(local::api(runtime)?, &files, keywords, tuning)?;
        Ok(Detector { spotter, gate: Gate::new(), ring: Ring::new(PRE_ROLL_MS.max(LEAD_MS)), always: false })
    }

    /// Run the model on every buffer, even in silence (to measure what the gate saves).
    pub fn always_on(mut self) -> Detector {
        self.always = true;
        self
    }

    /// The model is running (the gate is open), for measurements.
    pub fn awake(&self) -> bool {
        self.always || self.gate.open
    }

    /// One buffer of 16 kHz microphone audio.
    pub fn push(&mut self, chunk: &[i16]) -> Option<Heard> {
        let step = self.gate.step(crate::wav::rms(chunk), chunk.len());
        let lead = (step == Step::Opened).then(|| self.ring.last(LEAD_MS));
        self.ring.push(chunk);
        let wake = match (&step, self.always) {
            (Step::Closed, false) => None,
            (Step::Shut, false) => {
                self.spotter.reset();
                None
            }
            _ => {
                let audio = match lead {
                    Some(mut l) => {
                        l.extend_from_slice(chunk);
                        to_f32(&l)
                    }
                    None => to_f32(chunk),
                };
                self.spotter.feed(&audio)
            }
        };
        match (wake, step) {
            (Some(_), _) => Some(Heard::Wake(self.ring.last(PRE_ROLL_MS))),
            (None, Step::Speaking) => Some(Heard::Speech(self.ring.last(SPEECH_MS + LEAD_MS + 200))),
            (None, Step::Opened | Step::Again) => Some(Heard::Onset),
            (None, Step::Hushed) => Some(Heard::Quiet),
            _ => None,
        }
    }

    /// Start over (after the microphone was busy with a take).
    fn reset(&mut self) {
        self.spotter.reset();
        self.gate = Gate { floor: self.gate.floor, ..Gate::new() };
    }
}

/// The wake word listener: its own microphone stream, open for as long as this lives. Dropping it releases the mic.
pub struct Listener {
    stop: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Listener {
    /// Load the model and start listening; `heard` is called on the capture thread for each [`Heard`].
    pub fn start(heard: impl FnMut(Heard) + Send + 'static) -> Result<Listener> {
        Listener::with(Detector::new()?, heard)
    }

    /// [`Listener::start`] for another wake phrase and sensitivity (0–100).
    pub fn start_for(phrase: &str, sensitivity: u8, heard: impl FnMut(Heard) + Send + 'static) -> Result<Listener> {
        Listener::with(Detector::for_phrase(phrase, sensitivity)?, heard)
    }

    fn with(mut detector: Detector, mut heard: impl FnMut(Heard) + Send + 'static) -> Result<Listener> {
        let stop = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let mut was_muted = false;
        let m = muted.clone();
        let sink = move |chunk: &[i16]| {
            let now = m.load(Ordering::Relaxed);
            if now {
                was_muted = true;
                return;
            }
            if std::mem::take(&mut was_muted) {
                detector.reset();
            }
            if let Some(h) = detector.push(chunk) {
                heard(h);
            }
        };
        let thread = capture::stream(stop.clone(), Box::new(sink))?;
        Ok(Listener { stop, muted, thread: Some(thread) })
    }

    /// Ignore the microphone (while a take records it), or listen again.
    pub fn mute(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A take started by the wake word begins with it ("Foxy, open Spotify."): drop it, and a greeting before it,
/// and capitalise what is left ("Open Spotify.").
pub fn strip_wake_word(text: &str) -> String {
    strip_wake_phrase(text, keyword::DEFAULT_PHRASE)
}

const GREETINGS: [&str; 5] = ["hey", "hi", "ok", "okay", "hello"];

/// [`strip_wake_word`] for any wake phrase: its words are dropped from the start of `text` (a greeting the
/// transcript adds or leaves out is fine: "Hey Foxy" also strips "Foxy, …" and "OK Foxy, …").
pub fn strip_wake_phrase(text: &str, phrase: &str) -> String {
    let all: Vec<String> = phrase.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    let core: Vec<String> = match all.iter().position(|w| !GREETINGS.contains(&w.as_str())) {
        Some(i) => all[i..].to_vec(),
        None => all,
    };
    if core.is_empty() {
        return text.trim().to_string();
    }
    let starts_with_core = |s: &str| {
        let mut s = s;
        core.iter().all(|want| {
            let ok = words(s).is_some_and(|w| same_word(&w, want));
            s = skip_first(s);
            ok
        })
    };
    let mut rest = text.trim();
    if words(rest).is_some_and(|w| GREETINGS.contains(&w.as_str())) {
        let after = skip_first(rest);
        if starts_with_core(after) {
            rest = after;
        }
    }
    if !starts_with_core(rest) {
        return text.trim().to_string();
    }
    for _ in &core {
        rest = skip_first(rest);
    }
    let mut c = rest.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The same spoken word, allowing for how the speech engine may spell "Foxy" or "OK".
fn same_word(heard: &str, want: &str) -> bool {
    heard == want
        || (is_wake_word(heard) && is_wake_word(want))
        || (["ok", "okay"].contains(&heard) && ["ok", "okay"].contains(&want))
}

/// The first word of `s`, lowercase.
fn words(s: &str) -> Option<String> {
    s.split(|c: char| !c.is_alphanumeric()).find(|w| !w.is_empty()).map(str::to_lowercase)
}

/// `s` after its first word and the punctuation and spaces that follow it.
fn skip_first(s: &str) -> &str {
    let start = s.find(char::is_alphanumeric).unwrap_or(0);
    let end = s[start..].find(|c: char| !c.is_alphanumeric()).map_or(s.len(), |i| start + i);
    s[end..].trim_start_matches(|c: char| !c.is_alphanumeric())
}

/// How the speech engine may spell "Foxy".
fn is_wake_word(w: &str) -> bool {
    ["foxy", "foxie", "foxey", "foxi", "foxee", "foxxy"].contains(&w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_is_pinned_and_lands_where_the_loader_looks() {
        assert!(MODEL.url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/"));
        assert_eq!(MODEL.sha256.len(), 64);
        let kept: Vec<&str> = MODEL.keep.iter().map(|(_, d)| *d).collect();
        let want: Vec<String> = [ENCODER, DECODER, JOINER, "tokens.txt"].iter().map(|f| format!("{KWS_DIR}/{f}")).collect();
        assert_eq!(kept, want);
        assert!(MODEL.keep.iter().all(|(src, dst)| src == dst));
    }

    #[test]
    fn the_gate_sleeps_in_silence_and_wakes_for_speech() {
        let mut g = Gate::new();
        let buf = samples(100);
        for _ in 0..20 {
            assert_eq!(g.step(0.002, buf), Step::Closed, "a quiet room keeps it asleep");
        }
        assert_eq!(g.step(0.08, buf), Step::Opened);
        assert_eq!(g.step(0.08, buf), Step::Open);
        assert_eq!(g.step(0.08, buf), Step::Speaking, "{SPEECH_MS} ms of voice is speech");
        assert_eq!(g.step(0.08, buf), Step::Open, "reported once per stretch");
        for _ in 0..14 {
            assert_eq!(g.step(0.002, buf), Step::Open);
        }
        assert_eq!(g.step(0.002, buf), Step::Shut, "{HANG_MS} ms of quiet puts it back to sleep");
        assert_eq!(g.step(0.002, buf), Step::Closed);
    }

    #[test]
    fn a_cough_holds_for_a_moment_and_lets_go() {
        let mut g = Gate::new();
        let buf = samples(50);
        for _ in 0..10 {
            g.step(0.002, buf);
        }
        assert_eq!(g.step(0.1, buf), Step::Opened, "the first loud 50 ms is the onset");
        for _ in 0..5 {
            assert_eq!(g.step(0.002, buf), Step::Open);
        }
        assert_eq!(g.step(0.002, buf), Step::Hushed, "{QUIET_MS} ms of quiet: it was not speech");
        assert_eq!(g.step(0.002, buf), Step::Open, "reported once");
        assert_eq!(g.step(0.1, buf), Step::Again, "a new sound is a new onset");
        for _ in 0..3 {
            g.step(0.1, buf);
        }
        assert_eq!(g.step(0.1, buf), Step::Speaking, "{SPEECH_MS} ms of voice in all");
        for _ in 0..10 {
            assert_ne!(g.step(0.002, buf), Step::Hushed, "after speech, quiet is the end of a turn, not a cough");
        }
    }

    #[test]
    fn a_noisy_room_raises_the_bar() {
        let mut g = Gate::new();
        let buf = samples(100);
        assert_eq!(g.step(0.02, buf), Step::Closed, "the first buffer sets the floor");
        assert_eq!(g.step(0.03, buf), Step::Closed, "a little louder than the room is still the room");
        assert_eq!(g.step(0.2, buf), Step::Opened);
    }

    #[test]
    fn the_ring_keeps_the_latest_audio() {
        let mut r = Ring::new(100);
        r.push(&vec![1; samples(80)]);
        r.push(&vec![2; samples(50)]);
        let last = r.last(100);
        assert_eq!(last.len(), samples(100));
        assert_eq!(last.last(), Some(&2));
        assert_eq!(last.iter().filter(|&&x| x == 2).count(), samples(50));
        assert_eq!(r.last(1000).len(), samples(100));
    }

    #[test]
    fn the_wake_word_is_cut_from_the_request() {
        assert_eq!(strip_wake_word("Foxy, open Spotify."), "Open Spotify.");
        assert_eq!(strip_wake_word("Hey Foxy, what's the time?"), "What's the time?");
        assert_eq!(strip_wake_word("foxie open the downloads folder"), "Open the downloads folder");
        assert_eq!(strip_wake_word("Foxy."), "");
        assert_eq!(strip_wake_word("Hey, open Notepad."), "Hey, open Notepad.");
        assert_eq!(strip_wake_word("Fox News is on."), "Fox News is on.");
        assert_eq!(strip_wake_word("Open Spotify, Foxy."), "Open Spotify, Foxy.");
        assert_eq!(strip_wake_phrase("Hey Jarvis, open Paint.", "Hey Jarvis"), "Open Paint.");
        assert_eq!(strip_wake_phrase("Jarvis open Paint", "Hey Jarvis"), "Open Paint");
        assert_eq!(strip_wake_phrase("Okay Foxy, mute.", "OK Foxy"), "Mute.");
        assert_eq!(strip_wake_phrase("Hey Foxy what time is it", "Foxy"), "What time is it");
        assert_eq!(strip_wake_phrase("Jar open Paint", "Jarvis"), "Jar open Paint");
        assert_eq!(strip_wake_phrase("Computer, lights.", "ok computer"), "Lights.");
    }
}
