//! Fast, local, multilingual retrieval: BM25 over folded words plus BM25 over character n-grams, no model.
//!
//! Each document has several short **keys** (its title and every alias, in any language, each followed by the
//! app's name) and one **body** (steps and notes). A query is scored against every key; a document takes its best
//! key, plus a little for words found in its body. So a French query meets the French alias, a German compound
//! ("Bluetootheinstellungen") still meets "bluetooth" through its character n-grams, and a long list of aliases
//! never dilutes a short one.
//!
//! Scores are normalized by the query's own IDF mass: 1.0 means every query word (and n-gram) was found in one key.
//! Words the index has never seen count in that mass with the highest IDF, so "write a haiku about foxes" scores
//! low everywhere and nothing is suggested for it. That is what the injection threshold relies on.
//!
//! Paraphrases meet through **concepts** (`data/concepts.txt`): groups of words that mean the same across the five
//! languages ("raccourci", "Tastenkombi", "shortcut"). Every indexed word also indexes its concepts; a query word
//! scores the best of its own match and [`CONCEPT_WEIGHT`] times its concept's match.

use std::collections::HashMap;
use std::sync::OnceLock;

/// BM25 term-frequency saturation and length normalization.
const K1: f32 = 1.2;
const B_KEY: f32 = 0.5;
const B_BODY: f32 = 0.75;
/// Weight of the n-gram score against the word score inside a key.
const GRAM_WEIGHT: f32 = 0.6;
/// Weight of words found in the body.
const BODY_WEIGHT: f32 = 0.25;
/// A small bonus for documents about the app in front.
const APP_BONUS: f32 = 0.04;
/// What a match through a concept (a synonym, a translation) is worth against the same word.
const CONCEPT_WEIGHT: f32 = 0.7;

/// Words that say nothing about what to do, in English, French, German, Spanish and Arabic (already folded).
const STOPWORDS: &[&str] = &[
    // English.
    "a", "an", "the", "to", "of", "in", "on", "at", "for", "and", "or", "with", "my", "me", "please", "can", "you",
    "could", "would", "will", "i", "it", "is", "are", "this", "that", "be", "your", "from", "by", "as", "into", "then",
    "now", "some", "pls", "hey", "hi", "foxy", "just", "also", "there", "here", "its", "do", "does", "how", "where",
    "what", "which", "want", "need", "let", "us", "we", "via", "using", "use", "way", "should", "im", "id", "is",
    "am", "was", "get", "make", "so", "if", "out", "up",
    // French.
    "le", "la", "les", "un", "une", "des", "de", "du", "au", "aux", "et", "ou", "en", "dans", "sur", "pour", "avec",
    "mon", "ma", "mes", "ton", "ta", "tes", "sa", "ses", "ce", "cet", "cette", "ces", "je", "tu", "il", "elle",
    "nous", "vous", "on", "qui", "que", "quoi", "est", "sont", "peux", "peut", "pouvez", "stp", "svp", "moi", "toi",
    "te", "se", "ne", "pas", "comment", "faire", "fais", "veux", "voudrais", "par", "qu", "leur", "est-ce", "ca",
    "cela", "j", "l", "d", "c", "n", "s", "y", "a",
    // German.
    "der", "die", "das", "den", "dem", "des", "ein", "eine", "einen", "einem", "einer", "und", "oder", "zu", "zum",
    "zur", "im", "mit", "auf", "fur", "von", "vom", "ich", "du", "mein", "meine", "meinen", "meinem", "mir", "mich",
    "wie", "wo", "kann", "konnen", "bitte", "man", "ist", "sind", "es", "wird", "will", "mochte", "muss", "dass",
    "was", "welche", "welcher", "hier", "dort", "bei", "aus", "an",
    // Spanish.
    "el", "los", "las", "una", "unos", "unas", "del", "al", "y", "o", "para", "por", "con", "mi", "mis", "tu",
    "tus", "su", "sus", "como", "donde", "puedo", "puedes", "quiero", "que", "se", "me", "lo", "es", "esta",
    "este", "esto", "favor", "hacer", "hago",
    // Arabic (folded: hamza-alef to alef, ta marbuta to ha).
    "كيف", "في", "على", "من", "الى", "ان", "اريد", "هل", "ما", "عن", "لي", "ممكن", "هذا", "هذه", "او", "مع", "يمكنني",
    "اين", "انا", "لو", "سمحت", "فضلك", "من فضلك",
];

/// Lowercase, accents removed, Arabic letters normalized (diacritics and tatweel dropped, alef forms unified, ta
/// marbuta as ha, alef maqsura as ya), so every spelling of a word compares equal.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        for l in c.to_lowercase() {
            match l {
                'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => out.push('a'),
                'é' | 'è' | 'ê' | 'ë' => out.push('e'),
                'î' | 'ï' | 'í' | 'ì' => out.push('i'),
                'ô' | 'ö' | 'ó' | 'ò' | 'õ' => out.push('o'),
                'ù' | 'û' | 'ü' | 'ú' => out.push('u'),
                'ç' => out.push('c'),
                'ñ' => out.push('n'),
                'ÿ' => out.push('y'),
                'ß' => out.push_str("ss"),
                'œ' => out.push_str("oe"),
                'æ' => out.push_str("ae"),
                '\u{2019}' | '\u{2018}' => out.push('\''),
                // Arabic diacritics and tatweel.
                '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}' => {}
                'أ' | 'إ' | 'آ' | 'ٱ' => out.push('ا'),
                'ة' => out.push('ه'),
                'ى' => out.push('ي'),
                'ؤ' => out.push('و'),
                'ئ' => out.push('ي'),
                other => out.push(other),
            }
        }
    }
    out
}

fn is_arabic(token: &str) -> bool {
    token.chars().next().is_some_and(|c| ('\u{0600}'..='\u{06FF}').contains(&c))
}

/// One folded token to its index form: Latin plurals lose a final "s" (long words), Arabic words lose the
/// article "ال" (and "وال", "بال", "لل").
fn stem(token: &str) -> String {
    if is_arabic(token) {
        let mut t = token;
        for prefix in ["وال", "بال", "فال", "كال", "لل", "ال"] {
            if let Some(rest) = t.strip_prefix(prefix)
                && rest.chars().count() >= 2
            {
                t = rest;
                break;
            }
        }
        // Light suffix stripping: plural -ات, possessive -ها / -هم, feminine -ه (ta marbuta, folded).
        for suffix in ["ات", "ها", "هم", "ه"] {
            if let Some(rest) = t.strip_suffix(suffix)
                && rest.chars().count() >= 3
            {
                t = rest;
                break;
            }
        }
        return t.to_string();
    }
    let n = token.chars().count();
    if n >= 5 && token.ends_with('s') && !token.ends_with("ss") && !token.ends_with("us") && !token.ends_with("is") {
        return token[..token.len() - 1].to_string();
    }
    token.to_string()
}

/// The folded words of a text, stopwords dropped (one-letter tokens too, unless digits), stems applied.
pub fn words(text: &str) -> Vec<String> {
    fold(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .filter(|w| w.chars().count() >= 2 || w.chars().all(|c| c.is_ascii_digit()))
        .filter(|w| !STOPWORDS.contains(w))
        .map(stem)
        .collect()
}

pub(crate) fn hash(kind: u8, s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5 ^ u32::from(kind);
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Character 3- and 4-grams of each word, with word boundaries (" blu", "luet"…), hashed.
fn grams(ws: &[String]) -> Vec<u32> {
    let mut out = Vec::new();
    for w in ws {
        let chars: Vec<char> = format!(" {w} ").chars().collect();
        for n in 3..=4 {
            for g in chars.windows(n) {
                out.push(hash(2, &g.iter().collect::<String>()));
            }
        }
    }
    out
}

fn word_ids(ws: &[String]) -> Vec<u32> {
    ws.iter().map(|w| hash(1, w)).collect()
}

/// Word hash -> the concepts it belongs to (as term hashes).
fn concepts() -> &'static HashMap<u32, Vec<u32>> {
    static MAP: OnceLock<HashMap<u32, Vec<u32>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        let groups = include_str!("../../data/concepts.txt").lines().filter(|l| !l.starts_with(';') && !l.trim().is_empty());
        for (i, line) in groups.enumerate() {
            let concept = hash(4, &i.to_string());
            for w in line.split('|').flat_map(words) {
                let v = map.entry(hash(1, &w)).or_default();
                if !v.contains(&concept) {
                    v.push(concept);
                }
            }
        }
        map
    })
}

/// The concept terms of some words.
fn concept_ids(word_ids: &[u32]) -> Vec<u32> {
    let map = concepts();
    word_ids.iter().filter_map(|w| map.get(w)).flatten().copied().collect()
}

/// Postings: term -> (key or document, term frequency).
type Postings = HashMap<u32, Vec<(u32, u16)>>;

fn add(post: &mut Postings, unit: u32, terms: &[u32]) {
    let mut counts: HashMap<u32, u16> = HashMap::new();
    for t in terms {
        *counts.entry(*t).or_default() += 1;
    }
    for (t, n) in counts {
        post.entry(t).or_default().push((unit, n));
    }
}

/// The text of one document to index.
pub struct DocText<'a> {
    /// Title and aliases: each is one key.
    pub keys: Vec<&'a str>,
    /// Added to every key (the app's name), so "excel freeze panes" finds "Freeze panes" in Excel.
    pub app: &'a str,
    /// Steps, notes, commands.
    pub body: String,
}

/// A built index (immutable).
pub struct Index {
    key_doc: Vec<u32>,
    key_len_w: Vec<f32>,
    key_len_g: Vec<f32>,
    body_len: Vec<f32>,
    avg_w: f32,
    avg_g: f32,
    avg_body: f32,
    key_words: Postings,
    key_grams: Postings,
    body_words: Postings,
    apps: Vec<u32>,
    docs: usize,
    body_weight: f32,
}

/// One scored document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scored {
    pub doc: usize,
    pub score: f32,
}

fn idf(df: usize, n: usize) -> f32 {
    (1.0 + (n as f32 - df as f32 + 0.5) / (df as f32 + 0.5)).ln()
}

/// Per-term BM25 weight, normalized so a single occurrence in an average-length unit is 1.0.
fn tf_weight(tf: u16, len: f32, avg: f32, b: f32) -> f32 {
    let tf = f32::from(tf);
    let w = tf * (K1 + 1.0) / (tf + K1 * (1.0 - b + b * len / avg.max(1.0)));
    (w / (K1 + 1.0) * 2.0).min(1.25)
}

impl Index {
    pub fn build<'a>(docs: impl IntoIterator<Item = DocText<'a>>) -> Index {
        Index::build_weighted(docs, BODY_WEIGHT)
    }

    /// An index whose body words weigh `body_weight` against the keys (guides: their text is the body).
    pub fn build_weighted<'a>(docs: impl IntoIterator<Item = DocText<'a>>, body_weight: f32) -> Index {
        let mut ix = Index {
            key_doc: Vec::new(),
            key_len_w: Vec::new(),
            key_len_g: Vec::new(),
            body_len: Vec::new(),
            avg_w: 1.0,
            avg_g: 1.0,
            avg_body: 1.0,
            key_words: Postings::new(),
            key_grams: Postings::new(),
            body_words: Postings::new(),
            apps: Vec::new(),
            docs: 0,
            body_weight,
        };
        for (d, doc) in docs.into_iter().enumerate() {
            let app_words = words(doc.app);
            ix.apps.push(hash(3, &fold(doc.app.trim())));
            for key in &doc.keys {
                let mut ws = words(key);
                if ws.is_empty() {
                    continue;
                }
                ws.extend(app_words.iter().cloned());
                let unit = ix.key_doc.len() as u32;
                let (mut wi, gi) = (word_ids(&ws), grams(&ws));
                ix.key_len_w.push(wi.len() as f32);
                ix.key_len_g.push(gi.len() as f32);
                wi.extend(concept_ids(&wi));
                add(&mut ix.key_words, unit, &wi);
                add(&mut ix.key_grams, unit, &gi);
                ix.key_doc.push(d as u32);
            }
            let mut body = word_ids(&words(&doc.body));
            ix.body_len.push(body.len() as f32);
            body.extend(concept_ids(&body));
            add(&mut ix.body_words, d as u32, &body);
            ix.docs = d + 1;
        }
        let mean = |v: &[f32]| if v.is_empty() { 1.0 } else { v.iter().sum::<f32>() / v.len() as f32 };
        ix.avg_w = mean(&ix.key_len_w);
        ix.avg_g = mean(&ix.key_len_g);
        ix.avg_body = mean(&ix.body_len);
        ix
    }

    pub fn len(&self) -> usize {
        self.docs
    }

    pub fn is_empty(&self) -> bool {
        self.docs == 0
    }

    /// Distinct words known to the index (keys and bodies), as hashes: used to keep only procedure words.
    pub fn knows_word(&self, word: &str) -> bool {
        let h = hash(1, word);
        self.key_words.contains_key(&h) || self.body_words.contains_key(&h)
    }

    /// Adds one query word's matches to `acc` (per key or document): the word itself, or one of its concepts at
    /// [`CONCEPT_WEIGHT`], whichever is better. Returns the word's IDF (its share of the query's mass).
    fn match_word(&self, word: u32, post: &Postings, n: usize, acc: &mut [f32], tf: impl Fn(usize, u16) -> f32) -> f32 {
        let direct = post.get(&word);
        let i = idf(direct.map_or(0, Vec::len), n);
        let mut gain: HashMap<u32, f32> = HashMap::new();
        for &(u, f) in direct.into_iter().flatten() {
            gain.insert(u, i * tf(u as usize, f));
        }
        for c in concept_ids(&[word]) {
            let Some(cp) = post.get(&c) else { continue };
            let ic = idf(cp.len(), n).min(i);
            for &(u, f) in cp {
                let g = CONCEPT_WEIGHT * ic * tf(u as usize, f);
                let e = gain.entry(u).or_insert(0.0);
                if g > *e {
                    *e = g;
                }
            }
        }
        for (u, g) in gain {
            acc[u as usize] += g;
        }
        i
    }

    /// The best `k` documents for `query`, best first, with scores from 0 (nothing in common) to about 1 (every
    /// word in one key). `app`: the app in front, whose documents get a small bonus.
    pub fn search(&self, query: &str, k: usize, app: Option<&str>) -> Vec<Scored> {
        let mut qw = word_ids(&words(query));
        qw.sort_unstable();
        qw.dedup();
        if qw.is_empty() || self.key_doc.is_empty() {
            return Vec::new();
        }
        let mut qg = grams(&words(query));
        qg.sort_unstable();
        qg.dedup();
        let nk = self.key_doc.len();
        let mut acc_w = vec![0f32; nk];
        let mut acc_g = vec![0f32; nk];
        let mut mass_w = 0.0;
        for t in &qw {
            mass_w += self.match_word(*t, &self.key_words, nk, &mut acc_w, |u, tf| tf_weight(tf, self.key_len_w[u], self.avg_w, B_KEY));
        }
        let mut mass_g = 0.0;
        for t in &qg {
            let post = self.key_grams.get(t);
            let i = idf(post.map_or(0, Vec::len), nk);
            mass_g += i;
            for &(u, tf) in post.into_iter().flatten() {
                acc_g[u as usize] += i * tf_weight(tf, self.key_len_g[u as usize], self.avg_g, B_KEY);
            }
        }
        let mut best = vec![0f32; self.docs];
        for u in 0..nk {
            if acc_w[u] == 0.0 && acc_g[u] == 0.0 {
                continue;
            }
            let s = (acc_w[u] / mass_w.max(1e-6) + GRAM_WEIGHT * acc_g[u] / mass_g.max(1e-6)) / (1.0 + GRAM_WEIGHT);
            let d = self.key_doc[u] as usize;
            if s > best[d] {
                best[d] = s;
            }
        }
        let nd = self.docs;
        let mut mass_b = 0.0;
        let mut body = vec![0f32; nd];
        for t in &qw {
            mass_b += self.match_word(*t, &self.body_words, nd, &mut body, |d, tf| tf_weight(tf, self.body_len[d], self.avg_body, B_BODY));
        }
        let app = app.map(|a| hash(3, &fold(a.trim())));
        let mut out: Vec<Scored> = (0..nd)
            .filter(|&d| best[d] > 0.0 || body[d] > 0.0)
            .map(|d| {
                let mut score = best[d] + self.body_weight * (body[d] / mass_b.max(1e-6)).min(1.0);
                if app == Some(self.apps[d]) {
                    score += APP_BONUS;
                }
                Scored { doc: d, score }
            })
            .collect();
        let k = k.min(out.len());
        if k == 0 {
            return Vec::new();
        }
        out.select_nth_unstable_by(k - 1, |a, b| b.score.total_cmp(&a.score));
        out.truncate(k);
        out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc<'a>(keys: &[&'a str], app: &'a str, body: &str) -> DocText<'a> {
        DocText { keys: keys.to_vec(), app, body: body.to_string() }
    }

    #[test]
    fn folding_unifies_spellings() {
        assert_eq!(fold("Paramètres Écran"), "parametres ecran");
        assert_eq!(fold("Größe"), "grosse");
        assert_eq!(fold("الإعدادات"), "الاعدادات");
        assert_eq!(words("Ouvre les paramètres Bluetooth"), vec!["ouvre", "parametre", "bluetooth"]);
        assert_eq!(words("الوضع الداكن"), vec!["وضع", "داكن"]);
        assert_eq!(words("how do I open the files"), vec!["open", "file"]);
    }

    #[test]
    fn finds_by_alias_compound_and_language() {
        let ix = Index::build([
            doc(&["Bluetooth settings", "paramètres Bluetooth", "Bluetooth-Einstellungen", "إعدادات البلوتوث"], "Settings", "ms-settings:bluetooth"),
            doc(&["Dark mode", "mode sombre", "Dunkelmodus", "modo oscuro"], "Settings", "Personalization > Colors"),
            doc(&["New folder", "nouveau dossier", "Neuer Ordner"], "File Explorer", "ctrl+shift+n"),
        ]);
        let top = |q: &str| ix.search(q, 3, None).first().map(|s| s.doc);
        assert_eq!(top("open bluetooth settings"), Some(0));
        assert_eq!(top("Bluetootheinstellungen öffnen"), Some(0), "German compound via n-grams");
        assert_eq!(top("افتح إعدادات البلوتوث"), Some(0));
        assert_eq!(top("activer le mode sombre"), Some(1));
        assert_eq!(top("explorer new folder"), Some(2));
        let s = ix.search("write a haiku about foxes", 3, None);
        assert!(s.first().is_none_or(|s| s.score < 0.2), "{s:?}");
        assert!(ix.search("", 3, None).is_empty());
    }
}
