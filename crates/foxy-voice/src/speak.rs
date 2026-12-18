//! Spoken replies, offline: the Windows speech synthesizer (SAPI), on one thread of its own. [`say`] replaces
//! whatever is being said; [`stop`] silences it (the talk shortcut, Esc, a new request).

use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};

use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpVoice};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::HSTRING;

enum Cmd {
    Say(String),
    Stop,
}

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
                for cmd in rx {
                    let (text, flags) = match &cmd {
                        Cmd::Say(t) => (t.as_str(), SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0),
                        Cmd::Stop => ("", SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0),
                    };
                    // SAFETY: the string outlives the call (SAPI copies it for asynchronous speech).
                    let _ = unsafe { voice.Speak(&HSTRING::from(text), flags as u32, None) };
                }
            })
            .ok()?;
        Some(tx)
    })
    .as_ref()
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
        let _ = tx.send(Cmd::Stop);
    }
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
    fn markdown_is_read_as_words() {
        assert_eq!(speakable("**Done.** I opened `Paint`."), "Done. I opened Paint.");
        assert_eq!(speakable("See [the docs](https://example.com) now"), "See the docs now");
        assert_eq!(speakable("Steps:\n- one\n- two\n```\ncode\n```\nEnd"), "Steps: one two End");
        assert_eq!(speakable("# Title"), "Title");
        assert_eq!(speakable("[not a link"), "[not a link");
    }
}
