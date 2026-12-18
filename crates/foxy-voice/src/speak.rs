//! Spoken replies, offline: the Windows speech synthesizer (SAPI), on one thread of its own. [`say`] replaces
//! whatever is being said; [`stop`] silences it (the talk shortcut, Esc, a new request). While the user starts
//! talking over a reply it is turned down ([`duck`]) at once, and stopped only once real words are in; the words
//! already said are known ([`spoken`], from SAPI's word boundaries), and so is whether the wake word is being said
//! by Foxy himself right now ([`says_now`]), so his own voice never wakes him.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use windows::Win32::Media::Audio::{IAudioSessionManager, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPRS_IS_SPEAKING, SPVOICESTATUS, SpVoice};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::HSTRING;

enum Cmd {
    Say(String),
    Stop,
    Duck(bool),
}

/// Volume while the user talks over a reply (0..1): low enough not to cover them, high enough to be heard.
const DUCKED: f32 = 0.25;
/// How often the speech thread reads where the voice is while it talks.
const WATCH: Duration = Duration::from_millis(20);

/// Foxy is talking.
static SPEAKING: AtomicBool = AtomicBool::new(false);
/// Where the voice is in the current text (UTF-16 units: the word being said, and its length).
static WORD_POS: AtomicU32 = AtomicU32::new(0);
static WORD_LEN: AtomicU32 = AtomicU32::new(0);
/// The text being said (as sent to SAPI).
static TEXT: Mutex<String> = Mutex::new(String::new());

fn speaker() -> Option<&'static Sender<Cmd>> {
    static TX: OnceLock<Option<Sender<Cmd>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Cmd>();
        std::thread::Builder::new()
            .name("foxy-speech".into())
            .spawn(move || {
                // SAFETY: COM for this thread only; the voice lives and dies on it.
                let voice: Option<ISpVoice> = unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok()
                };
                let Some(voice) = voice else { return };
                // Ducking goes through this app's own audio session: the mixer applies it at once, where the
                // voice's own volume only reaches audio not yet synthesized (half a second later).
                let mut session: Option<ISimpleAudioVolume> = None;
                loop {
                    // While talking, look every few milliseconds where the voice is; otherwise just wait.
                    let cmd = if SPEAKING.load(Ordering::SeqCst) {
                        match rx.recv_timeout(WATCH) {
                            Ok(c) => Some(c),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    } else {
                        match rx.recv() {
                            Ok(c) => Some(c),
                            Err(_) => return,
                        }
                    };
                    match cmd {
                        Some(Cmd::Say(t)) => {
                            set_session(&mut session, 1.0);
                            WORD_POS.store(0, Ordering::SeqCst);
                            WORD_LEN.store(0, Ordering::SeqCst);
                            *TEXT.lock().unwrap_or_else(PoisonError::into_inner) = t.clone();
                            let flags = SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0;
                            // SAFETY: the string outlives the call (SAPI copies it for asynchronous speech).
                            let ok = unsafe { voice.Speak(&HSTRING::from(t.as_str()), flags as u32, None) }.is_ok();
                            SPEAKING.store(ok, Ordering::SeqCst);
                        }
                        Some(Cmd::Stop) => {
                            // SAFETY: as above; an empty purge stops the voice at once.
                            let _ = unsafe { voice.Speak(&HSTRING::new(), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None) };
                            SPEAKING.store(false, Ordering::SeqCst);
                        }
                        Some(Cmd::Duck(on)) => set_session(&mut session, if on { DUCKED } else { 1.0 }),
                        None => {}
                    }
                    if SPEAKING.load(Ordering::SeqCst) {
                        let mut st = SPVOICESTATUS::default();
                        // SAFETY: `st` is a valid out pointer; the bookmark pointer may be null.
                        if unsafe { voice.GetStatus(&mut st, std::ptr::null_mut()) }.is_ok() {
                            WORD_POS.store(st.ulInputWordPos, Ordering::SeqCst);
                            WORD_LEN.store(st.ulInputWordLen, Ordering::SeqCst);
                            if st.dwRunningState & (SPRS_IS_SPEAKING.0 as u32) == 0 && st.dwRunningState != 0 {
                                SPEAKING.store(false, Ordering::SeqCst);
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(tx)
    })
    .as_ref()
}

/// Set this app's audio session volume (found on first use, once the voice has played and the session exists).
fn set_session(session: &mut Option<ISimpleAudioVolume>, level: f32) {
    if session.is_none() {
        // SAFETY: COM is initialized on the speech thread that calls this; plain calls on objects it owns.
        *session = unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole))
                .and_then(|d| d.Activate::<IAudioSessionManager>(CLSCTX_ALL, None))
                .and_then(|m| m.GetSimpleAudioVolume(None, 0))
                .ok()
        };
    }
    if let Some(s) = session {
        // SAFETY: as above; a null event context is allowed.
        let _ = unsafe { s.SetMasterVolume(level, std::ptr::null()) };
    }
}

/// Say `text` (replacing anything being said).
pub fn say(text: &str) {
    let text = speakable(text);
    if text.is_empty() {
        return;
    }
    if let Some(tx) = speaker() {
        let _ = tx.send(Cmd::Say(text));
    }
}

/// Stop talking.
pub fn stop() {
    if let Some(tx) = speaker() {
        SPEAKING.store(false, Ordering::SeqCst);
        let _ = tx.send(Cmd::Stop);
    }
}

/// Turn the voice down (the user started talking over it) or back up.
pub fn duck(on: bool) {
    if let Some(tx) = speaker() {
        let _ = tx.send(Cmd::Duck(on));
    }
}

/// Foxy is talking right now.
pub fn speaking() -> bool {
    SPEAKING.load(Ordering::SeqCst)
}

/// The words of the current (or last) reply said so far, up to and including the word being said.
pub fn spoken() -> String {
    let text = TEXT.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let end = (WORD_POS.load(Ordering::SeqCst) + WORD_LEN.load(Ordering::SeqCst)) as usize;
    let units: Vec<u16> = text.encode_utf16().take(end).collect();
    String::from_utf16_lossy(&units)
}

/// Foxy is saying `name` (the wake word) himself right now, or just said it: a wake hit then is his own voice.
pub fn says_now(name: &str) -> bool {
    speaking() && says_at(&TEXT.lock().unwrap_or_else(PoisonError::into_inner), WORD_POS.load(Ordering::SeqCst) as usize, name)
}

/// Pure: does `name` occur in `text` from a little before the word at UTF-16 offset `pos` up to two words on?
/// (The wake word fires a fraction of a second after it was said; SAPI's word position may lead by a word.)
fn says_at(text: &str, pos: usize, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    if name.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    let units: Vec<u16> = lower.encode_utf16().collect();
    let from = pos.saturating_sub(40).min(units.len());
    let to = (pos + 24 + name.encode_utf16().count()).min(units.len());
    String::from_utf16_lossy(&units[from..to]).contains(&name)
}

/// Pure: the words of a reply as they should be read aloud: no Markdown marks, no code blocks, no link targets.
pub fn speakable(text: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        let line = line.trim_start_matches(['#', '>', ' ']).trim_start_matches("- ").trim_start_matches("* ");
        // [text](url) → text
        let mut l = String::new();
        let mut rest = line;
        while let Some(open) = rest.find('[') {
            match rest[open..].find("](").and_then(|m| rest[open + m..].find(')').map(|c| (m, open + m + c))) {
                Some((mid, close)) => {
                    l.push_str(&rest[..open]);
                    l.push_str(&rest[open + 1..open + mid]);
                    rest = &rest[close + 1..];
                }
                None => break,
            }
        }
        l.push_str(rest);
        let l: String = l.chars().filter(|c| !matches!(c, '*' | '`' | '_')).collect();
        if !l.trim().is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(l.trim());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foxys_own_wake_word_is_known_by_where_the_voice_is() {
        let text = "Sure. Foxy can open Paint for you, then save the picture in your Documents folder.";
        assert!(says_at(text, 6, "Foxy"), "while saying it");
        assert!(says_at(text, 17, "foxy"), "a word or two later");
        assert!(!says_at(text, 70, "Foxy"), "long after");
        assert!(!says_at("Opening Paint now.", 3, "Foxy"));
        assert!(!says_at(text, 6, ""));
    }

    #[test]
    fn markdown_is_read_as_words() {
        assert_eq!(speakable("**Done.** I opened `Paint`."), "Done. I opened Paint.");
        assert_eq!(speakable("See [the docs](https://example.com) now"), "See the docs now");
        assert_eq!(speakable("Steps:\n- one\n- two\n```\ncode\n```\nEnd"), "Steps: one two End");
        assert_eq!(speakable("# Title"), "Title");
        assert_eq!(speakable("[not a link"), "[not a link");
    }
}
