//! Foxy's interface language: the 17 languages the installer offers (plus "Automatic", the Windows display
//! language) and every user-facing string in each of them.
//!
//! ```
//! use foxy_core::i18n::{self, Lang, Msg};
//! i18n::set(Lang::Fr);
//! assert_eq!(i18n::t(Msg::Cancel), "Annuler");
//! assert_eq!(i18n::tf(Msg::SignInWith, &[("name", &"OpenRouter")]), "Se connecter avec OpenRouter");
//! # i18n::set(Lang::En);
//! ```
//!
//! The text lives in `i18n/<code>.rs`, one `(Msg, "text")` list per language; English (`en.rs`) has every
//! message and stands in for any another language leaves out. `build.rs` packs the lists into compact tables at
//! compile time and a language is unpacked the first time it is used. No dependencies.

use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

mod msg;
pub use msg::{COUNT, Msg};

// The text itself, compiled for the tests (build.rs compiles and packs it for everything else).
#[cfg(test)]
mod ar;
#[cfg(test)]
mod de;
#[cfg(test)]
mod en;
#[cfg(test)]
mod es;
#[cfg(test)]
mod fr;
#[cfg(test)]
mod it;
#[cfg(test)]
mod ja;
#[cfg(test)]
mod ko;
#[cfg(test)]
mod nl;
#[cfg(test)]
mod pl;
#[cfg(test)]
mod pt;
#[cfg(test)]
mod ptbr;
#[cfg(test)]
mod ru;
#[cfg(test)]
mod tr;
#[cfg(test)]
mod uk;
#[cfg(test)]
mod zhcn;
#[cfg(test)]
mod zhtw;

/// An interface language. The codes are the installer's (Inno Setup) language names, which it stores in
/// `FOXY_LANGUAGE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Lang {
    /// The Windows display language when Foxy has it, else English.
    #[default]
    Auto,
    En,
    Fr,
    Ar,
    De,
    Es,
    It,
    PtBr,
    Pt,
    Nl,
    Pl,
    Ru,
    Uk,
    Tr,
    Ja,
    Ko,
    ZhCn,
    ZhTw,
}

impl Lang {
    /// Every real language, in the installer's order.
    pub const ALL: [Lang; 17] = [
        Lang::En,
        Lang::Fr,
        Lang::Ar,
        Lang::De,
        Lang::Es,
        Lang::It,
        Lang::PtBr,
        Lang::Pt,
        Lang::Nl,
        Lang::Pl,
        Lang::Ru,
        Lang::Uk,
        Lang::Tr,
        Lang::Ja,
        Lang::Ko,
        Lang::ZhCn,
        Lang::ZhTw,
    ];

    /// Position in [`Lang::ALL`] (Auto counts as English).
    fn index(self) -> usize {
        Lang::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }

    /// The installer's code ("fr", "ptbr", "zhtw"…), or "auto".
    pub fn code(self) -> &'static str {
        match self {
            Lang::Auto => "auto",
            Lang::En => "en",
            Lang::Fr => "fr",
            Lang::Ar => "ar",
            Lang::De => "de",
            Lang::Es => "es",
            Lang::It => "it",
            Lang::PtBr => "ptbr",
            Lang::Pt => "pt",
            Lang::Nl => "nl",
            Lang::Pl => "pl",
            Lang::Ru => "ru",
            Lang::Uk => "uk",
            Lang::Tr => "tr",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::ZhCn => "zhcn",
            Lang::ZhTw => "zhtw",
        }
    }

    /// The BCP-47 tag ("fr", "pt-BR", "zh-TW"), for HTML `lang` attributes. Auto resolves first.
    pub fn tag(self) -> &'static str {
        match self.resolve() {
            Lang::PtBr => "pt-BR",
            Lang::Pt => "pt-PT",
            Lang::ZhCn => "zh-CN",
            Lang::ZhTw => "zh-TW",
            l => l.code(),
        }
    }

    /// The language's name in itself ("Français", "日本語"), for the language list. Auto has none: it shows
    /// [`Msg::LanguageAuto`].
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Auto => "",
            Lang::En => "English",
            Lang::Fr => "Français",
            Lang::Ar => "العربية",
            Lang::De => "Deutsch",
            Lang::Es => "Español",
            Lang::It => "Italiano",
            Lang::PtBr => "Português (Brasil)",
            Lang::Pt => "Português (Portugal)",
            Lang::Nl => "Nederlands",
            Lang::Pl => "Polski",
            Lang::Ru => "Русский",
            Lang::Uk => "Українська",
            Lang::Tr => "Türkçe",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::ZhCn => "中文(简体)",
            Lang::ZhTw => "中文(繁體)",
        }
    }

    /// The language's English name ("Brazilian Portuguese"), as the model is told to reply in it. Auto is
    /// resolved first.
    pub fn english_name(self) -> &'static str {
        match self.resolve() {
            Lang::Fr => "French",
            Lang::Ar => "Arabic",
            Lang::De => "German",
            Lang::Es => "Spanish",
            Lang::It => "Italian",
            Lang::PtBr => "Brazilian Portuguese",
            Lang::Pt => "Portuguese",
            Lang::Nl => "Dutch",
            Lang::Pl => "Polish",
            Lang::Ru => "Russian",
            Lang::Uk => "Ukrainian",
            Lang::Tr => "Turkish",
            Lang::Ja => "Japanese",
            Lang::Ko => "Korean",
            Lang::ZhCn => "Simplified Chinese",
            Lang::ZhTw => "Traditional Chinese",
            Lang::En | Lang::Auto => "English",
        }
    }

    /// Written right to left.
    pub fn is_rtl(self) -> bool {
        self == Lang::Ar
    }

    /// A language from an installer code ("ptbr", "zhtw"), a BCP-47 tag ("pt-BR", "zh-Hant-TW", "fr_CA"), or
    /// "auto" / "system" / "" for [`Lang::Auto`]. Case and `-`/`_` don't matter. None for anything else.
    pub fn parse(s: &str) -> Option<Lang> {
        let s = s.trim().to_ascii_lowercase().replace('_', "-");
        if matches!(s.as_str(), "" | "auto" | "automatic" | "system" | "default") {
            return Some(Lang::Auto);
        }
        let mut parts = s.split('-').filter(|p| !p.is_empty());
        let primary = parts.next()?;
        let rest: Vec<&str> = parts.collect();
        Some(match primary {
            "en" => Lang::En,
            "fr" => Lang::Fr,
            "ar" => Lang::Ar,
            "de" => Lang::De,
            "es" => Lang::Es,
            "it" => Lang::It,
            "nl" => Lang::Nl,
            "pl" => Lang::Pl,
            "ru" => Lang::Ru,
            "uk" => Lang::Uk,
            "tr" => Lang::Tr,
            "ja" => Lang::Ja,
            "ko" => Lang::Ko,
            "ptbr" => Lang::PtBr,
            "zhcn" | "zhsg" => Lang::ZhCn,
            "zhtw" | "zhhk" | "zhmo" => Lang::ZhTw,
            // Plain "pt" is Portugal's Portuguese, as in the installer.
            "pt" if rest.contains(&"br") => Lang::PtBr,
            "pt" => Lang::Pt,
            "zh" if rest.iter().any(|p| matches!(*p, "hant" | "tw" | "hk" | "mo")) => Lang::ZhTw,
            "zh" => Lang::ZhCn,
            _ => return None,
        })
    }

    /// The language of a Windows language id (`LANGID`, e.g. 0x040C for French), if Foxy has it.
    pub fn from_langid(id: u16) -> Option<Lang> {
        Some(match id & 0x3FF {
            0x09 => Lang::En,
            0x0C => Lang::Fr,
            0x01 => Lang::Ar,
            0x07 => Lang::De,
            0x0A => Lang::Es,
            0x10 => Lang::It,
            // Brazil is the only Portuguese sublanguage 1; Portugal is 2.
            0x16 if id >> 10 == 1 => Lang::PtBr,
            0x16 => Lang::Pt,
            0x13 => Lang::Nl,
            0x15 => Lang::Pl,
            0x19 => Lang::Ru,
            0x22 => Lang::Uk,
            0x1F => Lang::Tr,
            0x11 => Lang::Ja,
            0x12 => Lang::Ko,
            // Taiwan 0x0404, Hong Kong 0x0C04, Macao 0x1404 and neutral Traditional 0x7C04 use Traditional Chinese.
            0x04 if matches!(id, 0x0404 | 0x0C04 | 0x1404 | 0x7C04) => Lang::ZhTw,
            0x04 => Lang::ZhCn,
            _ => return None,
        })
    }

    /// [`Lang::Auto`] becomes the Windows display language (English when Foxy doesn't have it); others stay.
    pub fn resolve(self) -> Lang {
        match self {
            Lang::Auto => auto_from(windows_ui_language()),
            l => l,
        }
    }
}

/// What Automatic means for a Windows display language id (0 = unknown): that language, or English.
pub fn auto_from(langid: u16) -> Lang {
    Lang::from_langid(langid).unwrap_or(Lang::En)
}

#[cfg(windows)]
fn windows_ui_language() -> u16 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetUserDefaultUILanguage() -> u16;
    }
    GetUserDefaultUILanguage()
}

#[cfg(not(windows))]
fn windows_ui_language() -> u16 {
    0
}

/// The language in use (already resolved, never Auto), as an index into [`Lang::ALL`]. English until [`set`].
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Use `lang` from now on, everywhere in this process (Auto is resolved now).
pub fn set(lang: Lang) {
    CURRENT.store(lang.resolve().index() as u8, Ordering::Relaxed);
}

/// The language in use (never Auto).
pub fn current() -> Lang {
    Lang::ALL.get(CURRENT.load(Ordering::Relaxed) as usize).copied().unwrap_or(Lang::En)
}

/// The language a `FOXY_LANGUAGE` value asks for: Auto when it is missing or unknown.
pub fn from_setting(value: Option<&str>) -> Lang {
    value.and_then(Lang::parse).unwrap_or(Lang::Auto)
}

/// Text in the current language is read right to left.
pub fn rtl() -> bool {
    current().is_rtl()
}

/// `m` in the current language.
pub fn t(m: Msg) -> &'static str {
    t_in(current(), m)
}

/// `m` in `lang` (English when that language leaves it out).
pub fn t_in(lang: Lang, m: Msg) -> &'static str {
    or_english(strings(lang.resolve()).get(m as usize).copied().unwrap_or(""), m)
}

fn or_english(s: &'static str, m: Msg) -> &'static str {
    if s.is_empty() { strings(Lang::En).get(m as usize).copied().unwrap_or("") } else { s }
}

/// `m` in the current language with its `{name}` placeholders filled: `tf(Msg::HiName, &[("name", &"Kira")])`.
pub fn tf(m: Msg, args: &[(&str, &dyn Display)]) -> String {
    fill(t(m), args)
}

/// Replace each `{name}` in `text` by its value.
pub fn fill(text: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = text.to_string();
    for (name, value) in args {
        let key = format!("{{{name}}}");
        if out.contains(&key) {
            out = out.replace(&key, &value.to_string());
        }
    }
    out
}

/// One packed language (see build.rs): byte-pair encoded text and where each message ends once decoded.
struct Table {
    data: &'static [u8],
    /// (code, first, second) triples.
    pairs: &'static [u8],
    ends: &'static [u16; COUNT],
}

include!(concat!(env!("OUT_DIR"), "/i18n_tables.rs"));

/// Undo the byte-pair encoding.
fn decode(t: &Table) -> Vec<u8> {
    let mut map: [Option<(u8, u8)>; 256] = [None; 256];
    for &[code, a, b] in t.pairs.as_chunks::<3>().0 {
        map[code as usize] = Some((a, b));
    }
    let mut out = Vec::with_capacity(t.ends.last().copied().unwrap_or(0) as usize);
    let mut stack = Vec::new();
    for &b in t.data {
        stack.push(b);
        while let Some(c) = stack.pop() {
            match map[c as usize] {
                Some((x, y)) => stack.extend([y, x]),
                None => out.push(c),
            }
        }
    }
    out
}

/// A language's strings in id order, unpacked once (a few KB, kept for the life of the process).
fn strings(lang: Lang) -> &'static [&'static str] {
    static CACHE: [OnceLock<Vec<&'static str>>; 17] = [const { OnceLock::new() }; 17];
    let k = lang.index();
    CACHE[k].get_or_init(|| {
        let t = &TABLES[k];
        let Ok(text) = String::from_utf8(decode(t)) else { return Vec::new() };
        let text: &'static str = Box::leak(text.into_boxed_str());
        let mut start = 0;
        t.ends
            .iter()
            .map(|&end| {
                let s = text.get(start..end as usize).unwrap_or("");
                start = end as usize;
                s
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCES: [&[(Msg, &str)]; 17] = [
        en::T, fr::T, ar::T, de::T, es::T, it::T, ptbr::T, pt::T, nl::T, pl::T, ru::T, uk::T, tr::T, ja::T, ko::T,
        zhcn::T, zhtw::T,
    ];

    fn placeholders(s: &str) -> Vec<String> {
        let mut out: Vec<String> = s.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(n, _)| n.to_string())).collect();
        out.sort();
        out
    }

    #[test]
    fn every_message_has_english() {
        for &m in Msg::ALL {
            assert!(!t_in(Lang::En, m).trim().is_empty(), "{m:?} has no English text");
            assert_eq!(en::T.iter().filter(|(x, _)| *x == m).count(), 1, "{m:?} must be in en.rs exactly once");
        }
    }

    #[test]
    fn packed_tables_give_back_the_source_text() {
        for (k, src) in SOURCES.iter().enumerate() {
            let lang = Lang::ALL[k];
            for &(m, s) in src.iter() {
                assert_eq!(t_in(lang, m), s, "{lang:?} {m:?}");
            }
        }
    }

    #[test]
    fn translations_are_complete_and_keep_placeholders() {
        for (k, src) in SOURCES.iter().enumerate() {
            let lang = Lang::ALL[k];
            for &m in Msg::ALL {
                let n = src.iter().filter(|(x, _)| *x == m).count();
                assert!(n <= 1, "{lang:?} has {m:?} {n} times");
                assert!(n == 1, "{lang:?} is missing {m:?}");
                let s = t_in(lang, m);
                assert!(!s.trim().is_empty(), "{lang:?} {m:?} is empty");
                assert_eq!(placeholders(s), placeholders(t_in(Lang::En, m)), "{lang:?} {m:?}: {s}");
                assert!(!s.chars().any(|c| matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}')), "{lang:?} {m:?}: bidi controls");
            }
        }
    }

    #[test]
    fn missing_text_falls_back_to_english() {
        assert_eq!(or_english("", Msg::Cancel), "Cancel");
        assert_eq!(or_english("Annuler", Msg::Cancel), "Annuler");
        for l in Lang::ALL {
            assert_eq!(strings(l).len(), COUNT, "{l:?}");
        }
        assert_eq!(fill("{a} and {b}", &[("a", &1), ("b", &"two")]), "1 and two");
        assert_eq!(fill("no {x}", &[]), "no {x}");
    }

    #[test]
    fn tags_read_back_as_the_same_language() {
        for l in Lang::ALL {
            assert_eq!(Lang::parse(l.tag()), Some(l), "{}", l.tag());
            assert_eq!(Lang::parse(l.code()), Some(l), "{}", l.code());
        }
    }

    #[test]
    fn parses_installer_codes_and_bcp47_tags() {
        for l in Lang::ALL {
            assert_eq!(Lang::parse(l.code()), Some(l), "{l:?}");
            assert_eq!(Lang::parse(&l.code().to_uppercase()), Some(l), "{l:?}");
            assert!(!l.native_name().is_empty());
        }
        for (tag, want) in [
            ("pt-BR", Lang::PtBr),
            ("pt_br", Lang::PtBr),
            ("pt-PT", Lang::Pt),
            ("pt", Lang::Pt),
            ("zh-CN", Lang::ZhCn),
            ("zh-Hans", Lang::ZhCn),
            ("zh-SG", Lang::ZhCn),
            ("zh", Lang::ZhCn),
            ("zh-TW", Lang::ZhTw),
            ("zh_TW", Lang::ZhTw),
            ("zh-Hant-HK", Lang::ZhTw),
            ("zh-HK", Lang::ZhTw),
            ("fr-CA", Lang::Fr),
            ("en-GB", Lang::En),
            ("de-AT", Lang::De),
            ("es-419", Lang::Es),
            ("ar-SA", Lang::Ar),
            ("uk-UA", Lang::Uk),
            ("ja-JP", Lang::Ja),
            ("ko-KR", Lang::Ko),
            (" auto ", Lang::Auto),
            ("", Lang::Auto),
            ("System", Lang::Auto),
        ] {
            assert_eq!(Lang::parse(tag), Some(want), "{tag}");
        }
        assert_eq!(Lang::parse("xx"), None);
        assert_eq!(Lang::parse("et-EE"), None);
        assert_eq!(from_setting(Some("klingon")), Lang::Auto);
        assert_eq!(from_setting(None), Lang::Auto);
        assert_eq!(from_setting(Some("de")), Lang::De);
    }

    #[test]
    fn automatic_follows_windows_or_falls_back_to_english() {
        for (id, want) in [
            (0x0409, Lang::En),
            (0x0809, Lang::En),
            (0x040C, Lang::Fr),
            (0x0C0C, Lang::Fr),
            (0x0407, Lang::De),
            (0x0C0A, Lang::Es),
            (0x0416, Lang::PtBr),
            (0x0816, Lang::Pt),
            (0x0401, Lang::Ar),
            (0x0422, Lang::Uk),
            (0x0411, Lang::Ja),
            (0x0412, Lang::Ko),
            (0x0804, Lang::ZhCn),
            (0x1004, Lang::ZhCn),
            (0x0404, Lang::ZhTw),
            (0x0C04, Lang::ZhTw),
            // Estonian, Hindi, unknown: English.
            (0x0425, Lang::En),
            (0x0439, Lang::En),
            (0, Lang::En),
        ] {
            assert_eq!(auto_from(id), want, "{id:#06x}");
        }
        assert_ne!(Lang::Auto.resolve(), Lang::Auto);
        assert_eq!(Lang::Auto.english_name(), Lang::Auto.resolve().english_name());
    }

    #[test]
    fn english_names_for_the_model() {
        assert_eq!(Lang::PtBr.english_name(), "Brazilian Portuguese");
        assert_eq!(Lang::ZhTw.english_name(), "Traditional Chinese");
        assert_eq!(Lang::Ar.english_name(), "Arabic");
        assert!(Lang::Ar.is_rtl() && !Lang::Fr.is_rtl());
    }
}
