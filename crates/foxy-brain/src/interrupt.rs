//! What the user means when they talk or type to Foxy while a task runs: stop it, hold it, let it go on, change
//! it, line up another request, replace it, ask something on the side, answer an approval or a question, or
//! nothing at all (a "mm-hmm", a cough taken for speech).
//!
//! Exact commands by rule ("stop", "attends", "ok go on", "чекай", "算了"), plus yes/no and the time, in every
//! language Foxy speaks: these act at once. Everything else is weighed locally by the rules' cue words and a learned
//! model ([`learned`], trained on ~7,300 lines in 16 languages) in well under a millisecond, then sorted by the
//! model while the task holds ([`ask_first`], [`ask_model`]: ~0.5 s); the local verdict is the fallback when it
//! can't answer in time. Measured once each on two fresh 500-line held-out sets in 14 languages: 96.4% and 97.8%
//! (local alone 88.6% and 91.4%, the old rules alone 49.8% and 53.8%).
//!
//! [`control`] keeps the state that follows from it: running, holding, paused, waiting for the user, the queue.

pub mod control;
pub mod learned;

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::llm::{Client, Event, Opts};
use crate::router::{self, Route};

/// What the user meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Intent {
    /// Stop the task now (it stays resumable for a while).
    Stop,
    /// Hold the task until told to go on. No timeout.
    Pause,
    /// Go on (after a pause, a takeover, or a stop a moment ago).
    Resume,
    /// A change to the running task: it is told at once, and a model call in flight is asked again with it.
    Steer,
    /// Another request, for when this one is over.
    Queue,
    /// Drop this task and do another one ([`Verdict::text`]).
    Replace,
    /// A question on the side; the task never stops for it.
    Side(Side),
    /// Allow the action on the approval card.
    Yes,
    /// Deny it.
    No,
    /// Not meant for the task: filler words, thanks, an empty take.
    Noise,
    /// The answer to the question Foxy asked (ask_user).
    Answer,
}

impl Intent {
    /// A stable short name (tests, logs): "stop", "side", …
    pub fn name(self) -> &'static str {
        match self {
            Intent::Stop => "stop",
            Intent::Pause => "pause",
            Intent::Resume => "resume",
            Intent::Steer => "steer",
            Intent::Queue => "queue",
            Intent::Replace => "replace",
            Intent::Side(_) => "side",
            Intent::Yes => "yes",
            Intent::No => "no",
            Intent::Noise => "noise",
            Intent::Answer => "answer",
        }
    }
}

/// What a side question asks about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Time,
    Date,
    /// "What are you doing?"
    Status,
    /// "How long left?", "Are you almost done?"
    Eta,
    /// Anything else: a separate light model call answers it.
    Other,
}

/// What Foxy is waiting for from the user, if anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Awaiting {
    #[default]
    Nothing,
    /// An Allow / Deny card is up.
    Approval,
    /// Foxy asked a question (ask_user).
    Question,
}

/// Where the words are heard.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ctx<'a> {
    /// The running task's request (for "is this about the same thing?").
    pub goal: &'a str,
    pub awaiting: Awaiting,
}

/// The classifier's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub intent: Intent,
    /// What to act on: the new request for [`Intent::Queue`] and [`Intent::Replace`] (without "then…",
    /// "forget that…"), the user's words otherwise.
    pub text: String,
    /// A rule decided it. False when it is a guess from the local model or the default (a steer).
    pub sure: bool,
}

impl Verdict {
    fn new(intent: Intent, text: impl Into<String>, sure: bool) -> Verdict {
        Verdict { intent, text: text.into(), sure }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Words

/// One word of the user's text: folded (lowercase, no accents, Arabic letters unified) and where it is in the
/// original text.
#[derive(Clone, Debug)]
struct Tok {
    w: String,
    start: usize,
}

/// Lowercase, accents off, Arabic diacritics and letter variants unified ("Arrête" → "arrete", "ألغِ" → "الغ").
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        match c {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => out.push('a'),
            'è' | 'é' | 'ê' | 'ë' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' => out.push('i'),
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => out.push('o'),
            'ù' | 'ú' | 'û' | 'ü' => out.push('u'),
            'ç' => out.push('c'),
            'ñ' => out.push('n'),
            'ß' => out.push_str("ss"),
            'œ' => out.push_str("oe"),
            'أ' | 'إ' | 'آ' | 'ٱ' => out.push('ا'),
            'ى' => out.push('ي'),
            'ة' => out.push('ه'),
            'ؤ' => out.push('و'),
            'ئ' => out.push('ي'),
            // Harakat, tanween, shadda, sukun, dagger alef, tatweel.
            '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}' => {}
            c => out.push(c),
        }
    }
    out
}

/// The folded words of `text` with their byte offsets. Apostrophes and hyphens split words ("qu'est-ce" →
/// "qu", "est", "ce"; "don't" → "don", "t").
fn toks(text: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        let inside = c.is_alphanumeric() || ('\u{064B}'..='\u{065F}').contains(&c) || c == '\u{0670}' || c == '\u{0640}';
        match (inside, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                let w = fold(&text[s..i]);
                if !w.is_empty() {
                    out.push(Tok { w, start: s });
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Phrases folded and split the way [`toks`] splits the user's words.
fn phrases(list: &[&str]) -> HashSet<Vec<String>> {
    list.iter().map(|p| toks(p).into_iter().map(|t| t.w).collect::<Vec<_>>()).filter(|p| !p.is_empty()).collect()
}

macro_rules! table {
    ($name:ident, $list:expr) => {
        fn $name() -> &'static HashSet<Vec<String>> {
            static T: OnceLock<HashSet<Vec<String>>> = OnceLock::new();
            T.get_or_init(|| phrases(&$list))
        }
    };
}

/// Names and polite words that change nothing, wherever they are at the edges.
const EDGE: &[&str] = &[
    "foxy", "fox", "foxie", "hey foxy", "ok foxy", "okay foxy", "فوكسي", "please", "pls", "plz", "now", "right now", "stp", "svp", "s'il te plait",
    "s'il te plaît", "s'il vous plaît", "maintenant", "bitte", "jetzt", "sofort", "por favor", "porfa", "ahora", "ya mismo", "من فضلك", "لو سمحت",
    "الان", "الآن", "توا", "هلأ", "هلق", "دلوقتي",
];
/// Small words people start with ("ok, stop", "alright go on"): dropped when more follows.
const LEAD: &[&str] = &[
    "ok", "okay", "alright", "all right", "so", "um", "uh", "hmm", "oh", "well", "hey", "bon", "alors", "euh", "ah", "eh", "ben", "na", "pues",
    "bueno", "oye", "طيب", "يعني",
];

table!(edge, EDGE);
table!(no_lead, ["no", "non", "nein", "nee", "لا"]);
// Words that come with a stop, a wait or a go-on and change nothing ("just stop", "cancel the whole thing").
table!(stop_fill, [
    "just", "actually", "the whole thing", "everything", "all of it", "all", "it", "that", "simply", "right there", "for now", "on",
    "là", "tout", "einfach", "alles", "jetzt", "todo", "eso", "كل شي", "كل شيء", "خلاص", "الموضوع",
    "the task", "this task", "the whole task", "task", "la tâche", "toute la tâche", "die aufgabe", "die ganze aufgabe", "la tarea", "toda la tarea", "المهمة", "المهمة كلها", "ganz", "damit",
]);
table!(pause_fill, [
    "let me check", "let me think", "let me see", "i'm thinking", "je réfléchis", "laisse moi réfléchir", "je regarde", "ich überlege",
    "lass mich überlegen", "lass mich nachdenken", "déjame pensar", "déjame ver", "خليني أشوف", "خليني افكر", "شوية", "شوي", "شويه", "bitte",
    "kurz", "mal", "un peu", "un poco", "a bit", "please",
]);
table!(resume_fill, [
    "you can", "now", "where you left off", "from where you stopped", "from where you left off", "tu peux", "vous pouvez", "là où tu t'étais arrêté",
    "du kannst", "jetzt", "puedes", "ya", "ahora", "تقدر", "تقدري", "هلأ", "هلق", "توا", "دلوقتي", "الآن", "geht's", "go",
]);
table!(and_t, ["and", "et", "und", "y", "e", "و"]);
table!(connect_t, ["and", "et", "und", "y", "e", "و", "then", "puis", "dann", "luego", "ثم", "just", "juste", "einfach", "simplemente", "mejor"]);
// Words before a "forget that" that change nothing ("no, actually forget that…").
table!(replace_pre, ["no", "non", "nein", "nee", "ach", "ach nee", "actually", "en fait", "eigentlich", "en realidad", "oh", "uh", "um", "ok", "لا", "خلاص"]);
// "Forget X and do Y": the verbs that drop what Foxy does.
table!(forget_t, ["forget", "drop", "scratch", "oublie", "laisse", "vergiss", "lass", "olvida", "deja", "انسى", "انس", "خلي", "اترك", "بدل"]);
// "Instead" words that make what follows a request of its own.
table!(instead_w, ["instead", "plutôt", "lieber", "stattdessen", "mejor", "en cambio", "بدلا", "بدل"]);
table!(lead, LEAD);
table!(stop_t, [
    "stop", "stop it", "stop that", "stop this", "stop now", "stop everything", "stop right now", "stop right there", "stop doing that", "cancel",
    "cancel it", "cancel that", "cancel everything", "cancel the task", "abort", "abort it", "quit", "halt", "enough", "that's enough",
    "that is enough", "never mind", "nevermind", "forget it", "forget about it", "just stop", "kill it", "cut it out", "end it", "end the task",
    "arrête", "arrete", "arrête toi", "arrêtez", "arrête tout", "arrête ça", "stoppe", "annule", "annule ça", "annule tout", "laisse tomber",
    "oublie", "oublie ça", "ça suffit", "c'est bon arrête", "abandonne", "stopp", "hör auf", "hören sie auf", "aufhören", "abbrechen", "brich ab",
    "vergiss es", "lass es", "lass gut sein", "genug", "schluss", "anhalten", "para", "parar", "para ya", "para eso", "detente", "deténte", "alto",
    "basta", "ya basta", "cancela", "cancélalo", "cancelar", "olvídalo", "déjalo", "deja", "توقف", "قف", "ألغِ", "الغاء", "إلغاء", "أوقف", "كفى",
    "انس الأمر", "لا تكمل", "ستوب", "وقف", "الغي", "خلاص", "انسى الموضوع", "انس الموضوع", "cancel the whole thing", "on arrête", "arrête là",
    "on arrête là", "cancela todo", "doch nicht", "ach nee doch nicht", "stop that", "drop it",
    "kill", "kill the task", "don't bother", "dont bother", "no need", "hör ganz auf", "hör sofort auf", "brich ab", "brich alles ab",
    "i changed my mind", "changed my mind", "i've changed my mind", "scrap that", "scrap it", "scrap the whole thing", "call it off",
    "not anymore", "no longer needed", "not needed anymore", "hat sich erledigt", "ya no hace falta", "no hace falta", "olvídate",
    "j'ai changé d'avis", "plus besoin", "c'est plus la peine", "ich hab's mir anders überlegt", "cambié de idea",
    // Italian, Portuguese, Dutch, Polish, Turkish, Russian, Ukrainian, Japanese, Korean, Chinese.
    "fermati", "basta così", "annulla", "lascia perdere", "lascia stare", "ho cambiato idea", "non serve più", "pare", "para com isso",
    "chega", "deixa pra lá", "deixa para lá", "esquece", "esqueça", "cancela isso", "mudei de ideia", "não precisa mais", "hou op",
    "stop ermee", "laat maar", "laat maar zitten", "annuleer", "vergeet het", "przestań", "anuluj", "zapomnij",
    "nieważne", "rozmyśliłem się", "rozmyśliłam się", "już nie trzeba", "iptal", "iptal et", "vazgeç", "vazgeçtim", "boş ver", "bırak",
    "gerek yok", "стоп", "хватит", "отмена", "отмени", "забудь", "не надо", "я передумал", "я передумала", "передумал", "перестань",
    "уже не надо", "досить", "скасуй", "скасувати", "не треба", "передумав", "передумала", "вже не треба", "やめて", "止めて", "ストップ",
    "キャンセル", "もういい", "もういいよ", "やっぱりいい", "やっぱりいいや", "中止", "中止して", "그만", "그만해", "멈춰", "취소", "취소해",
    "됐어", "됐어요", "停", "停下", "停止", "别做了", "別做了", "算了", "取消", "不用了", "不要了",
]);
table!(pause_t, [
    "wait", "wait a sec", "wait a second", "wait a minute", "wait a moment", "hold on", "hold on a sec", "hold on a second", "hang on",
    "hang on a sec", "hang on a second", "one sec", "one second", "one moment", "one minute", "just a sec", "just a second", "just a moment",
    "just a minute", "a sec", "a second", "a moment", "a minute", "pause", "pause it", "pause that", "pause the task", "hold", "hold it", "hold up",
    "give me a sec", "give me a second", "give me a minute", "give me a moment", "not yet", "hold that thought", "attends", "attend", "attendez",
    "une seconde", "un instant", "une minute", "une sec", "deux secondes", "un moment", "une petite seconde", "pause", "mets en pause",
    "mets pause", "pas encore", "patiente", "attends un peu", "warte", "wart mal", "warte mal", "warte kurz", "moment", "einen moment",
    "moment mal", "kurz warten", "sekunde", "eine sekunde", "augenblick", "einen augenblick", "halt mal", "noch nicht", "espera", "espere",
    "un momento", "un segundo", "momento", "un momentito", "pausa", "aguanta", "todavía no", "aún no", "انتظر", "لحظة", "ثانية", "استنى",
    "مهلا", "ليس بعد", "دقيقة", "minute", "اصبر", "استنى شوي", "hang on a minute", "wait up", "moment s'il te plaît", "wart",
    "brb", "be right back", "i'll be right back", "hang tight", "sit tight", "one moment please",
    "aspetta", "aspetta un attimo", "un attimo", "un attimo solo", "espera aí", "peraí", "pera aí", "pera", "calma aí", "só um minuto",
    "um momento", "um segundo", "wacht", "wacht even", "momentje", "even wachten", "chwila", "chwileczkę", "poczekaj", "czekaj", "zaczekaj",
    "bekle", "bir saniye", "bir dakika", "dur bi", "bi dakika", "dur bir dakika", "подожди", "погоди", "секунду", "минутку", "постой",
    "зачекай", "почекай", "хвилинку", "секундочку", "ちょっと待って", "待って", "まって", "ちょっとまって", "少々お待ちください", "잠깐",
    "잠깐만", "잠시만", "기다려", "잠깐만요", "等一下", "等等", "稍等", "先等一下", "暂停", "暫停",
]);
table!(resume_t, [
    "continue", "go on", "keep going", "carry on", "go ahead", "resume", "proceed", "go", "go go", "you can continue", "you can go on",
    "you can go ahead", "keep at it", "back to work", "unpause", "go for it", "all yours", "your turn", "i'm done", "done go ahead", "continue then",
    "continuer", "continuez", "vas y", "allez", "allez y", "tu peux continuer", "vous pouvez continuer", "reprends", "reprend", "reprenez",
    "poursuis", "on continue", "c'est bon", "à toi", "weiter", "mach weiter", "macht weiter", "weitermachen", "fortfahren", "los", "leg los",
    "du kannst weitermachen", "du kannst weiter", "sigue", "seguir", "continúa", "continua", "adelante", "dale", "prosigue", "puedes seguir",
    "puedes continuar", "sigue adelante", "vamos", "كمل", "اكمل", "أكمل", "استمر", "تابع", "واصل", "يلا", "هيا", "تكمل", "تكملي", "keep going", "reprendre",
    "continuer", "weiter geht's", "weitermachen", "seguir", "continuar",
    "vai avanti", "prosegui", "riprendi", "pode continuar", "segue", "continue aí", "ga door", "ga maar door", "doorgaan", "kontynuuj",
    "dalej", "możesz kontynuować", "devam", "devam et", "продолжай", "давай дальше", "продовжуй", "далі", "続けて", "つづけて",
    "続けてください", "계속해", "계속", "계속해 줘", "继续", "繼續", "继续吧", "繼續吧",
]);
table!(noise_t, [
    "mm", "mmm", "mhm", "mm hmm", "mm hm", "uh huh", "hmm", "hm", "uh", "um", "ah", "oh", "eh", "ok", "okay", "yeah", "yes", "yep", "right", "alright",
    "cool", "nice", "great", "good", "thanks", "thank you", "sure", "i see", "got it", "euh", "hein", "ouais", "oui", "bon", "ah bon", "d'accord",
    "ok d'accord", "merci", "super", "génial", "parfait", "äh", "ähm", "ja", "gut", "danke", "toll", "aha", "genau", "vale", "bueno", "gracias",
    "sí", "si", "claro", "ya", "vale vale", "شكرا", "تمام", "طيب", "حسنا", "ممم", "اه", "ايوه",
    "wow", "lol", "haha", "hahaha", "lmao", "omg", "oh wow", "nice one",
]);
// Approval answers: every word one of these ("yeah go ahead", "oui vas-y", "sí, adelante").
table!(yes_w, [
    "yes", "yeah", "yep", "yup", "ok", "okay", "sure", "allow", "allowed", "approve", "approved", "confirm", "confirmed", "go", "ahead", "do", "it",
    "fine", "alright", "of", "course", "please", "oui", "ouais", "d'accord", "vas", "y", "autorise", "confirme", "bien", "sûr", "ja", "klar",
    "mach", "erlauben", "erlaubt", "genehmigt", "si", "sí", "claro", "vale", "dale", "adelante", "permite", "permitir", "hazlo", "نعم", "موافق",
    "حسنا", "اسمح", "تمام", "أكيد", "طيب", "ايوه", "go for it", "jo", "passt", "ايه", "اي", "اه", "yes please", "absolutely", "vas y",
    "sì", "va", "bene", "certo", "sim", "pode", "prima", "oké", "tak", "dobrze", "jasne", "evet", "tamam", "olur", "да", "давай", "конечно", "ладно", "так", "добре", "звісно", "はい", "いいよ", "うん", "どうぞ", "네", "예", "응", "좋아", "好", "好的", "可以", "行", "发吧", "發吧", "是的",
    "aywa", "aiwa", "aywah", "na3am", "ih", "ey", "eyh", "ab3at", "eb3at",
]);
table!(no_w, [
    "no", "nope", "nah", "deny", "denied", "don", "dont", "not", "never", "refuse", "decline", "block", "non", "pas", "jamais", "refuse",
    "nein", "nee", "nicht", "ablehnen", "verweigern", "nunca", "deniega", "rechaza", "لا", "ارفض", "رفض", "ممنوع",
    "não", "nao", "nee", "nie", "hayır", "hayir", "нет", "не", "ні", "いいえ", "だめ", "ダメ", "いや", "아니", "아니요", "아니오", "안돼", "不", "不要", "不行", "别", "別",
    "la2", "laa", "le2",
]);
// Starts that drop the task for another one; what follows is the new request.
table!(replace_t, [
    "forget that", "forget it", "forget about that", "forget about it", "never mind that", "never mind", "nevermind", "scratch that",
    "cancel that", "change of plans", "change of plan", "new plan", "laisse tomber", "oublie ça", "oublie", "annule ça", "change de plan",
    "drop that", "drop it", "do something else", "fais autre chose", "mach was anderes", "haz otra cosa", "doch nicht", "بدل هذا",
    "بدل ذلك",
    "vergiss das", "vergiss es", "lass das", "olvida eso", "olvídalo", "deja eso", "انس ذلك", "انسى ذلك", "انس الأمر", "اترك هذا",
]);
// Starts that replace the task with the rest of the sentence as said ("fais plutôt une liste…").
table!(instead_t, [
    "do this instead", "instead do", "fais plutôt", "à la place", "mach lieber", "mach stattdessen", "en vez de eso", "en lugar de eso",
    "mejor haz", "بدلا من ذلك",
]);
table!(queue_start, [
    "then", "and then", "after that", "after this", "afterwards", "after you're done", "when you're done", "when you are done",
    "when you're finished", "when you are finished", "once you're done", "once you are done", "once done", "when done", "when finished",
    "next", "later", "ensuite", "et ensuite", "après ça", "après cela", "après", "puis", "et puis", "quand tu as fini", "quand tu auras fini",
    "une fois fini", "une fois que tu as fini", "plus tard", "dann", "und dann", "danach", "anschließend", "später", "wenn du fertig bist",
    "als nächstes", "luego", "y luego", "después", "después de eso", "quand t'as fini", "quand t'auras fini", "y después",
    "and later", "and after that", "and when you're done", "بعد ما تخلص", "وبعد ما تخلص", "لما تخلص", "cuando termines", "cuando acabes", "más tarde", "a continuación", "ثم",
    "بعد ذلك", "بعدها", "عندما تنتهي", "لما تخلص", "لاحقا", "بعد ما تخلص",
    "عند الانتهاء", "بعد الانتهاء", "لما تكمل", "كي تكمل", "وقت تكمل", "بعد ما تكمل",
]);
table!(queue_end, [
    "when you're done", "when you are done", "when you're finished", "when you are finished", "once you're done", "after that", "afterwards",
    "later", "when done", "when finished", "after this", "quand tu as fini", "quand tu auras fini", "plus tard", "après", "ensuite",
    "wenn du fertig bist", "danach", "später", "cuando termines", "cuando acabes", "después", "más tarde", "عندما تنتهي", "لاحقا", "بعد ذلك",
]);
// Starts that change the running task.
table!(steer_t, [
    "actually", "instead", "rather", "no", "nope", "not that", "not the", "not this", "the other", "the other one", "use", "make it", "make sure",
    "make them", "also", "and also", "plus", "oh and", "and", "but", "wait", "sorry", "i meant", "i mean", "i said", "change", "switch", "try",
    "don't", "do not", "without", "with", "only", "just", "skip", "include", "add", "remove", "put", "set", "careful", "be careful", "keep", "leave",
    "en fait", "plutôt", "non", "pas ça", "pas le", "pas la", "pas celui", "l'autre", "utilise", "prends", "aussi", "et aussi", "mais",
    "attends", "je voulais dire", "change", "mets", "ajoute", "enlève", "sans", "avec", "seulement", "juste", "n'oublie pas", "fais attention",
    "garde", "eigentlich", "lieber", "nein", "nicht", "nicht das", "nicht den", "nicht die", "den anderen", "die andere", "das andere", "nimm",
    "benutze", "verwende", "auch", "und auch", "aber", "warte", "ich meinte", "mach es", "ohne", "mit", "nur", "vergiss nicht", "füge",
    "en realidad", "mejor", "eso no", "el otro", "la otra", "usa", "utiliza", "toma", "también", "y también", "pero", "espera", "quise decir",
    "cambia", "pon", "agrega", "añade", "quita", "sin", "con", "solo", "sólo", "no olvides", "que sea", "hazlo", "زيد", "كمان", "خليه",
    "خليها", "حط", "في الواقع", "بل", "بدلا", "لا", "ليس", "الآخر",
    "الأخرى", "استخدم", "خذ", "أيضا", "وأيضا", "لكن", "انتظر", "أقصد", "قصدي", "غير", "ضع", "أضف", "احذف", "بدون", "مع", "فقط",
]);
// Verbs that start a request of its own ("open Spotify"): such a request, about something else, is lined up.
table!(launch_t, [
    "open", "launch", "start", "play", "go to", "search", "search for", "look up", "google", "check", "turn on", "turn off", "show", "show me",
    "find", "remind me", "set a timer", "create", "write", "send", "call", "ouvre", "ouvrir", "lance", "joue", "mets", "cherche", "recherche",
    "vérifie", "regarde", "allume", "éteins", "montre", "trouve", "rappelle moi", "öffne", "starte", "spiel", "spiele", "such", "suche",
    "schalte", "zeig", "zeige", "finde", "prüfe", "abre", "inicia", "pon", "reproduce", "busca", "revisa", "enciende", "apaga", "muestra",
    "encuentra", "افتح", "شغل", "ابحث", "اعرض", "تحقق", "أطفئ", "شوف", "اعمل", "شغل لي", "look for", "cherche moi", "such", "recuérdame",
    "rappelle", "erinnere", "ذكرني", "lance moi", "mach mal",
]);
// Words that point back at what Foxy is doing ("send it", "close that"): the request is about the task.
table!(anaphora_t, [
    "it", "this", "that", "these", "those", "them", "ça", "cela", "ceci", "celui", "celle", "es", "das", "dies", "diese", "ihn", "eso", "esto",
    "ello", "lo", "هذا", "هذه", "ذلك",
]);
// "Can you…", "peux-tu…": a request, not a question.
table!(request_q, [
    "can you", "could you", "would you", "will you", "can we", "could we", "peux tu", "tu peux", "pourrais tu", "pouvez vous", "kannst du",
    "könntest du", "können sie", "puedes", "podrías", "puede", "هل يمكنك", "ممكن",
]);
table!(time_t, [
    "what time is it", "what's the time", "what is the time", "the time", "time", "quelle heure est il", "il est quelle heure", "quelle heure",
    "wie spät ist es", "wie viel uhr ist es", "wieviel uhr ist es", "qué hora es", "que hora es", "كم الساعة", "ما الوقت", "قداش الوقت",
    "قداش الساعة", "كم الوقت", "الساعة كم", "addesh el se3a",
    "今何時", "今何時ですか", "何時", "几点了", "现在几点", "现在几点了", "現在幾點", "幾點了", "몇 시야", "지금 몇 시야", "몇시야", "지금 몇시야", "который час", "сколько времени", "котра година", "che ore sono", "che ora è", "que horas são", "que horas sao", "hoe laat is het", "która godzina", "saat kaç",
]);
table!(date_t, [
    "what's the date", "what is the date", "the date", "what day is it", "what's today", "today's date", "quel jour sommes nous", "on est quel jour",
    "quelle date", "quel jour on est", "welcher tag ist heute", "welches datum", "qué día es hoy", "a qué fecha", "ما التاريخ", "أي يوم",
    "今日は何日", "今天几号", "今天幾號", "오늘 며칠이야", "какое сегодня число", "che giorno è oggi", "que dia é hoje", "welke dag is het", "jaki dziś dzień", "bugün ayın kaçı",
]);
table!(status_t, [
    "what are you doing", "what're you doing", "what are you up to", "where are you at", "what's happening", "what is happening",
    "what's going on", "what is going on", "how's it going", "how is it going", "status", "progress", "qu'est ce que tu fais", "que fais tu",
    "tu fais quoi", "où en es tu", "tu en es où", "t'en es où", "ça avance", "was machst du", "was tust du", "wie weit bist du", "wie läuft es",
    "qué estás haciendo", "qué haces", "cómo va", "ماذا تفعل", "شو عم تعمل", "وين وصلت", "ماذا تفعل الآن", "شنو تعمل", "شو بتعمل",
    "ايش تسوي", "بتعمل ايه", "شو عم تساوي",
]);
table!(eta_t, [
    "how long", "how much longer", "how long left", "are you done", "almost done", "are you finished", "when will you be done", "combien de temps",
    "bientôt fini", "tu as fini", "t'as fini", "wie lange", "bist du fertig", "cuánto falta", "cuánto tiempo", "ya terminaste", "falta mucho",
    "كم تبقى", "متى تنتهي", "هل انتهيت",
]);
const QUESTION_WORDS: &[&str] = &[
    "what", "who", "where", "when", "why", "how", "which", "is", "are", "does", "did", "was", "were", "quoi", "qui", "où", "quand", "pourquoi",
    "comment", "quel", "quelle", "quels", "quelles", "combien", "est ce", "wer", "wo", "wann", "warum", "wie", "welche", "welcher", "ما", "أين",
    "متى", "لماذا", "كيف", "هل", "كم",
];
/// Spanish question words, only with their accents ("que sea ida y vuelta" is not a question; "qué hora es" is).
const QUESTION_ES: &[&str] = &["qué", "quién", "dónde", "cuándo", "cómo", "cuál", "cuánto", "cuánta", "cuántos", "por qué"];
table!(question_w, QUESTION_WORDS);
// Words too common to tell whether two requests are about the same thing.
table!(common_t, [
    "the", "and", "for", "with", "from", "this", "that", "your", "about", "open", "please", "some", "make", "write", "dans", "pour", "avec", "une",
    "des", "les", "der", "die", "das", "und", "mit", "für", "los", "las", "una", "con", "para",
]);

/// The longest phrase in the tables, in words.
const MAX_PHRASE: usize = 6;

fn words_of(ts: &[Tok]) -> Vec<&str> {
    ts.iter().map(|t| t.w.as_str()).collect()
}

/// The longest phrase of `table` that `ws` starts with (its length in words).
fn starts(table: &HashSet<Vec<String>>, ws: &[&str]) -> Option<usize> {
    (1..=ws.len().min(MAX_PHRASE)).rev().find(|&n| table.contains(&ws[..n].iter().map(|s| s.to_string()).collect::<Vec<_>>()))
}

/// The longest phrase of `table` that `ws` ends with.
fn ends(table: &HashSet<Vec<String>>, ws: &[&str]) -> Option<usize> {
    (1..=ws.len().min(MAX_PHRASE)).rev().find(|&n| table.contains(&ws[ws.len() - n..].iter().map(|s| s.to_string()).collect::<Vec<_>>()))
}

fn is(table: &HashSet<Vec<String>>, ws: &[&str]) -> bool {
    !ws.is_empty() && table.contains(&ws.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// `ws` contains a phrase of `table` anywhere.
fn contains(table: &HashSet<Vec<String>>, ws: &[&str]) -> bool {
    (0..ws.len()).any(|i| starts(table, &ws[i..]).is_some())
}

/// `ws` is made only of phrases from `main` (at least one) and from `filler` (e.g. "okay stop, that's enough",
/// "c'est bon, continue", "halt, stopp").
fn only(main: &HashSet<Vec<String>>, filler: &[&HashSet<Vec<String>>], ws: &[&str]) -> bool {
    // reach[i]: (the first i words can be covered, with a main phrase among them)
    let n = ws.len();
    let mut reach = vec![(false, false); n + 1];
    reach[0] = (true, false);
    for i in 0..n {
        let (ok, has) = reach[i];
        if !ok {
            continue;
        }
        for k in 1..=(n - i).min(MAX_PHRASE) {
            let p = &ws[i..i + k];
            let got = if is(main, p) {
                Some(true)
            } else if filler.iter().any(|f| is(f, p)) {
                Some(has)
            } else {
                None
            };
            if let Some(h) = got {
                reach[i + k].0 = true;
                reach[i + k].1 |= h;
            }
        }
    }
    reach[n] == (true, true)
}

/// `ts` without names and polite words at both ends, and repeated words once ("stop stop stop").
fn core(mut ts: Vec<Tok>) -> Vec<Tok> {
    loop {
        let ws = words_of(&ts);
        if let Some(n) = starts(edge(), &ws) {
            ts.drain(..n);
        } else if let Some(n) = ends(edge(), &ws) {
            ts.truncate(ts.len() - n);
        } else {
            break;
        }
    }
    ts.dedup_by(|a, b| a.w == b.w);
    ts
}

/// `ts` without the small words people start with, when more follows ("ok, stop" → "stop").
fn unled(ts: &[Tok]) -> &[Tok] {
    let mut rest = ts;
    while let Some(n) = starts(lead(), &words_of(rest)) {
        if n >= rest.len() {
            break;
        }
        rest = &rest[n..];
    }
    rest
}

/// The original text from word `from` on, without connectors at its ends ("and open my calendar instead" →
/// "open my calendar").
fn rest_of(text: &str, ts: &[Tok], from: usize) -> String {
    const CONNECT: &[&str] = &["and", "et", "und", "y", "e", "و", "then", "puis", "dann", "luego", "ثم", "instead", "stattdessen"];
    let mut ts = &ts[from.min(ts.len())..];
    while ts.first().is_some_and(|t| CONNECT.contains(&t.w.as_str())) {
        ts = &ts[1..];
    }
    let Some(first) = ts.first() else { return String::new() };
    let mut out = text[first.start..].trim().trim_end_matches(['.', '!', '?', '؟']).trim().to_string();
    for tail in [" instead", " à la place", " stattdessen", " en su lugar", " بدلا من ذلك"] {
        if out.to_lowercase().ends_with(tail) {
            out.truncate(out.len() - tail.len());
        }
    }
    out.trim().trim_end_matches([',', ';']).trim().to_string()
}

/// Content words of a text (for "is it about the same thing?").
fn content(ws: &[&str]) -> HashSet<String> {
    ws.iter().filter(|w| w.chars().count() >= 3 && !is(common_t(), &[w])).map(|w| w.to_string()).collect()
}

/// The request points back at the task ("send it") or shares a content word with it.
fn related(ws: &[&str], goal: &str) -> bool {
    if ws.iter().any(|w| is(anaphora_t(), &[w])) {
        return true;
    }
    let g = toks(goal);
    let goal_words = content(&words_of(&g));
    content(ws).iter().any(|w| goal_words.contains(w))
}

/// Says it as a question ("…?", "¿…", "what…", "est-ce que…") rather than as a request ("can you…").
fn is_question(text: &str, ws: &[&str]) -> bool {
    if ws.is_empty() || starts(request_q(), ws).is_some() {
        return false;
    }
    let t = text.trim();
    let low = t.to_lowercase();
    let low = low.trim_start_matches(|c: char| !c.is_alphanumeric());
    t.ends_with('?') || t.ends_with('؟') || t.starts_with('¿') || starts(question_w(), ws).is_some() || QUESTION_ES.iter().any(|q| low.starts_with(&format!("{q} ")))
}

fn side_of(ws: &[&str]) -> Option<Side> {
    if ws.len() > 8 {
        return None;
    }
    if is(time_t(), ws) || starts(time_t(), ws).is_some_and(|n| n >= 3) {
        return Some(Side::Time);
    }
    if is(date_t(), ws) || (starts(date_t(), ws).is_some_and(|n| n >= 3)) || contains(date_t(), ws) && ws.len() <= 5 {
        return Some(Side::Date);
    }
    if contains(eta_t(), ws) {
        return Some(Side::Eta);
    }
    if contains(status_t(), ws) {
        return Some(Side::Status);
    }
    None
}

/// The new request in `body` from word `from` on, when it is one: it starts with a verb that asks for something
/// ("open…", "such…") or says "instead" ("lieber…", "mejor…").
fn new_request(said: &str, body: &[Tok], from: usize) -> Option<String> {
    let ws = words_of(body);
    let mut i = from;
    while i < ws.len() && is(connect_t(), &[ws[i]]) {
        i += 1;
    }
    let rest = &ws[i.min(ws.len())..];
    let unjoined = arabic_unjoined(rest).unwrap_or_default();
    let unjoined: Vec<&str> = unjoined.iter().map(String::as_str).collect();
    let asks = [rest, &unjoined[..]].iter().any(|r| starts(launch_t(), r).is_some() || starts(instead_w(), r).is_some() || german_launch(r));
    asks.then(|| rest_of(said, body, i)).filter(|r| !r.is_empty())
}

/// "Mach den Rechner auf", "schalte … ein": German verbs whose particle comes last.
fn german_launch(ws: &[&str]) -> bool {
    matches!(ws.first(), Some(&("mach" | "mache" | "schalt" | "schalte" | "mach's" | "ruf")))
        && matches!(ws.last(), Some(&("auf" | "an" | "ein" | "aus")))
}

/// How the rules reached a verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// The whole utterance is a command ("stop", "ok go on", "mm-hmm") or the answer to what Foxy waits for.
    Exact,
    /// A cue word decided it ("then…", "actually…", "forget that…").
    Cue,
    /// No rule: the local decision model's or the default's guess.
    Guess,
}

/// How the rules and the learned model are weighed where the rules have only a cue or a guess: the rules'
/// intent gets a head start, and a verdict is sure when it leads the next one by `margin`. Tuned on the dev sets
/// (`cargo run --release -p foxy-brain --example train_interrupt`), never on the held-out ones.
#[derive(Clone, Copy, Debug)]
pub struct Blend {
    pub cue: f32,
    pub guess: f32,
    pub margin: f32,
}

pub const BLEND: Blend = Blend { cue: 0.6, guess: 0.0, margin: 0.3 };

/// What the user means by `text`, said or typed while a task runs (or waits for them). Local and instant: exact
/// commands by rule, everything else by the rules and the learned model ([`learned`]) together. Not
/// [`Verdict::sure`] when they disagree and neither is clearly right: the app then asks the model once
/// ([`ask_model`]) while the task holds.
pub fn classify(text: &str, ctx: &Ctx) -> Verdict {
    classify_with(text, ctx, BLEND, learned::model())
}

#[doc(hidden)]
pub fn classify_with(text: &str, ctx: &Ctx, blend: Blend, model: Option<&learned::Model>) -> Verdict {
    let (r, how) = by_rules(text, ctx);
    let Some(m) = model else { return r };
    if how == Rule::Exact && (ctx.awaiting == Awaiting::Nothing || matches!(r.intent, Intent::Stop | Intent::Pause)) {
        return r;
    }
    let said = text.trim();
    let all = core(toks(said));
    let ws = words_of(&all);
    let p = m.probs(&learned::features(said, ctx.goal));
    let at = |i: Intent| learned::LABELS.iter().position(|l| l.name() == i.name());
    if ctx.awaiting != Awaiting::Nothing {
        // "Never mind, abort the task", "no, cancel everything": the task is called off, the card or question with it.
        // On an approval card a bare "no" is a no ("nie, nie wysyłaj"): only a word that calls the task off makes it a
        // stop. A question's answer can be anything, so there the model alone may decide when it is very sure.
        for (i, cue) in [(Intent::Stop, stop_t()), (Intent::Pause, pause_t())] {
            let pi = at(i).map_or(0.0, |k| p[k]);
            let alone = ctx.awaiting == Awaiting::Question && pi >= 0.92;
            if alone || pi >= 0.5 && contains(cue, &ws) {
                return Verdict::new(i, said, true);
            }
        }
        // An answer, a yes or a no stands; anything else is weighed as if nothing were waiting.
        if how == Rule::Exact {
            return r;
        }
    }
    let mut s = p.clone();
    if let Some(k) = at(r.intent) {
        s[k] += if how == Rule::Cue { blend.cue } else { blend.guess };
    }
    let mut order: Vec<usize> = (0..s.len()).collect();
    order.sort_by(|a, b| s[*b].total_cmp(&s[*a]));
    let intent = learned::LABELS[order[0]];
    // Whether words belong to this task or are a request of their own is a matter of meaning: a change that shares
    // nothing with the task ("dim the screen a bit" while booking flights), or a request lined up without a cue,
    // goes to the model.
    let hinges = match intent {
        Intent::Steer => !related(&ws, ctx.goal),
        Intent::Queue => starts(queue_start(), words_of(unled(&all)).as_slice()).is_none() && ends(queue_end(), &ws).is_none(),
        _ => false,
    };
    let sure = s[order[0]] - s[order[1]] >= blend.margin && !hinges;
    if intent.name() == r.intent.name() {
        return Verdict { sure, ..r };
    }
    let intent = match intent {
        Intent::Side(_) => Intent::Side(side_of(&words_of(unled(&all))).unwrap_or(Side::Other)),
        i => i,
    };
    Verdict::new(intent, request_text(intent, said), sure)
}

/// The words are one of the plain commands ("stop", "wait", "continue", "thanks", a yes or no on a card): the
/// verdict needs no model, whatever it is.
pub fn exact(text: &str, ctx: &Ctx) -> bool {
    by_rules(text, ctx).1 == Rule::Exact
}

/// Whether the model sorts these words ([`ask_model`], while the task holds) before Foxy acts on them: everything
/// but a plain command, when nothing waits for an answer. On fresh test sets the model beats the local verdict on
/// such words, and this beats asking it only when the local verdict is unsure (fifth held-out set: 97.8% against
/// 97.0%; local alone 91.4%). It answers in about half a second; the local verdict is the fallback.
pub fn ask_first(text: &str, ctx: &Ctx) -> bool {
    ctx.awaiting == Awaiting::Nothing && !exact(text, ctx)
}

/// `v` after the model sorted `said` as `intent` ([`ask_model`]): sure now, with the words to act on for it.
pub fn decided(said: &str, v: Verdict, intent: Intent) -> Verdict {
    if intent.name() == v.intent.name() {
        return Verdict { sure: true, ..v };
    }
    Verdict::new(intent, request_text(intent, said.trim()), true)
}

/// What to act on for a verdict the learned model reached: the new request without "then…" or "forget that…"
/// for a queue or a replace, the words as said otherwise.
fn request_text(intent: Intent, said: &str) -> String {
    let all = core(toks(said));
    let body = unled(&all);
    let ws = words_of(body);
    match intent {
        Intent::Replace => {
            // The first request after what is dropped ("no leave the files, play some music instead"), else what
            // follows the first comma, else all of it.
            if let Some(r) = (1..ws.len()).find_map(|i| new_request(said, body, i)) {
                return r;
            }
            if let Some(i) = body.iter().position(|t| said[..t.start].trim_end().ends_with([',', '.', ';', '!', '،', '，', '。'])).filter(|&i| i > 0) {
                return rest_of(said, body, i);
            }
            said.to_string()
        }
        Intent::Queue => {
            if let Some(n) = starts(queue_start(), &ws).filter(|&n| n < ws.len()) {
                return rest_of(said, body, n);
            }
            if let Some(n) = ends(queue_end(), &ws).filter(|&n| n < ws.len()) {
                return rest_of(&said[..body[ws.len() - n].start], body, 0);
            }
            said.to_string()
        }
        _ => said.to_string(),
    }
}

/// The rules' verdict, and how sure they are of it.
fn by_rules(text: &str, ctx: &Ctx) -> (Verdict, Rule) {
    let said = text.trim();
    let all = core(toks(said));
    let ws_all = words_of(&all);
    let body = unled(&all);
    let ws = words_of(body);
    let v = |i: Intent| (Verdict::new(i, said, true), Rule::Exact);
    if ws.is_empty() {
        return v(Intent::Noise);
    }
    // The commands that always count, whatever Foxy waits for.
    if only(stop_t(), &[lead(), edge(), no_lead(), stop_fill()], &ws_all) {
        return v(Intent::Stop);
    }
    if only(pause_t(), &[lead(), edge(), pause_fill()], &ws_all) {
        return v(Intent::Pause);
    }
    match ctx.awaiting {
        Awaiting::Question => return v(Intent::Answer),
        Awaiting::Approval => {
            let first_no = ws_all.first().is_some_and(|w| is(no_w(), &[w]));
            if first_no || ws_all.len() <= 5 && ws_all.iter().any(|w| is(no_w(), &[w])) {
                return v(Intent::No);
            }
            // "Yes", "oui vas-y", and a yes with what to do ("sure, send it", "ايه ابعت").
            let yes_len = (1..=ws_all.len()).rev().find(|&n| only(yes_w(), &[edge()], &ws_all[..n])).unwrap_or(0);
            if yes_len > 0 && ws_all.len() - yes_len <= 3 {
                return v(Intent::Yes);
            }
        }
        Awaiting::Nothing => {}
    }
    if only(resume_t(), &[lead(), edge(), resume_fill()], &ws_all) {
        return v(Intent::Resume);
    }
    if only(noise_t(), &[lead(), edge()], &ws_all) || ws.len() == 1 && ws[0].chars().count() <= 1 {
        return v(Intent::Noise);
    }
    // "Forget that, open Spotify", "non en fait, fais autre chose : …": a new task. With nothing after it (or only
    // more of the same: "never mind, just forget it"), it is a stop.
    let pre: Vec<usize> = (0..ws.len().min(4)).filter(|&i| i == 0 || only(replace_pre(), &[], &ws[..i])).collect();
    for &i in &pre {
        if let Some(n) = starts(replace_t(), &ws[i..]) {
            let rest = &ws[i + n..];
            if rest.is_empty() || only(stop_t(), &[lead(), edge(), stop_fill(), connect_t()], rest) || only(stop_fill(), &[lead(), edge()], rest) {
                return v(Intent::Stop);
            }
            return (Verdict::new(Intent::Replace, rest_of(said, body, i + n), true), Rule::Cue);
        }
        if starts(instead_t(), &ws[i..]).is_some() {
            return (Verdict::new(Intent::Replace, rest_of(said, body, i), true), Rule::Cue);
        }
    }
    // "Stop, open Spotify instead", "déjalo, mejor busca trenes", "forget the files, just open Chrome".
    if let Some(n) = starts(stop_t(), &ws).or_else(|| starts(forget_t(), &ws).map(|_| 1))
        && n < ws.len()
    {
        let comma = body.get(n).is_some_and(|t| said[..t.start].trim_end().ends_with([',', '.', ';', '!', '،']));
        let next = (n..ws.len().min(n + 4)).find_map(|i| new_request(said, body, i));
        if let Some(next) = next.or_else(|| comma.then(|| rest_of(said, body, n)).filter(|r| !r.is_empty())) {
            return (Verdict::new(Intent::Replace, next, true), Rule::Cue);
        }
    }
    // "Then open Spotify", "open Spotify when you're done", "and later check the weather".
    let lead_in = usize::from(ws.len() > 1 && is(and_t(), &[ws[0]]));
    let unjoined = arabic_unjoined(&ws);
    let queued = starts(queue_start(), &ws[lead_in..])
        .map(|n| rest_of(said, body, lead_in + n))
        .or_else(|| unjoined.as_ref().and_then(|u| starts(queue_start(), &u.iter().map(String::as_str).collect::<Vec<_>>())).map(|n| rest_of(said, body, n)))
        .or_else(|| {
            ends(queue_end(), &ws).filter(|&n| n < ws.len()).map(|n| {
                let cut = body[ws.len() - n].start;
                rest_of(&said[..cut], body, 0)
            })
        });
    if let Some(next) = queued.filter(|n| !n.is_empty()) {
        let nw: Vec<String> = toks(&next).into_iter().map(|t| t.w).collect();
        let nw: Vec<&str> = nw.iter().map(String::as_str).collect();
        // "…then send it": part of this task.
        let intent = if nw.iter().any(|w| is(anaphora_t(), &[w])) { Intent::Steer } else { Intent::Queue };
        return (Verdict::new(intent, if intent == Intent::Queue { next } else { said.to_string() }, true), Rule::Cue);
    }
    if let Some(side) = side_of(&ws) {
        return (Verdict::new(Intent::Side(side), said, true), Rule::Cue);
    }
    if starts(steer_t(), &ws).is_some() || unjoined.is_some_and(|u| starts(steer_t(), &u.iter().map(String::as_str).collect::<Vec<_>>()).is_some()) {
        return (Verdict::new(Intent::Steer, said, true), Rule::Cue);
    }
    if is_question(said, &ws) {
        return (Verdict::new(Intent::Side(Side::Other), said, true), Rule::Cue);
    }
    // No rule: the local decision model.
    let d = router::decide(said, false);
    let about_task = related(&ws, ctx.goal);
    let v = match d.route {
        Route::Chat if ws.len() <= 4 && d.route_p >= 0.7 => Verdict::new(Intent::Noise, said, true),
        Route::Answer if d.route_p >= 0.6 && !about_task => Verdict::new(Intent::Side(Side::Other), said, false),
        _ if !about_task && (starts(launch_t(), &ws).is_some() || german_launch(&ws)) => Verdict::new(Intent::Queue, said, false),
        _ => Verdict::new(Intent::Steer, said, about_task),
    };
    (v, Rule::Guess)
}

/// Arabic joins "and" to the next word ("وبعد", "وأيضا"): the words with it split off, when the first has it.
fn arabic_unjoined(ws: &[&str]) -> Option<Vec<String>> {
    let first = ws.first()?;
    let rest = first.strip_prefix('و').filter(|r| r.chars().count() >= 2)?;
    Some(std::iter::once(rest.to_string()).chain(ws[1..].iter().map(|w| w.to_string())).collect())
}

/// When the rules are unsure: one small model call decides between changing the running task, lining the words
/// up as a request of their own, replacing the task, or a question on the side. None when it can't tell in
/// time (`limit`); the caller keeps the local verdict.
pub fn ask_model(client: &Client, goal: &str, text: &str, limit: Duration) -> Option<Intent> {
    let prompt = "You sort what a user says or types to their desktop assistant while it is busy with a task on their PC. \
        It may be in any language, a voice transcript without punctuation, with filler words and typos. Reply with exactly one word:\n\
        STOP - cancel the current task, with nothing else for the assistant to do instead, also said indirectly \
        (\"no no stop, don't rename anything\", \"I changed my mind about Paris\", \"you know what, forget VLC\", \
        \"never mind the restaurant, we're eating at home\" - a reason or something the user does themselves is not a new task)\n\
        PAUSE - hold the task for now, also said indirectly (\"wait\", \"not yet\", \"brb gotta take this call\", \
        \"hang tight, I'm asking my wife\", \"one sec, someone's at the door\")\n\
        RESUME - go on after a pause (\"ok go ahead\", \"ok I'm back, you can finish the email\")\n\
        STEER - changes, corrects or adds to the current task (\"make it more formal\", \"only direct flights\", \"also add milk\", \
        \"use Chrome\", \"then send it\", \"wait for the page to load\")\n\
        QUEUE - a separate request for after the current task (\"then open Spotify\", \"when you're done check the weather\", \
        or a plain unrelated request such as \"turn on dark mode\")\n\
        REPLACE - drop the current task and do another named thing instead (\"forget that, open Spotify\", \
        \"no leave the files, play some music\", \"skip the restaurant, order a pizza\")\n\
        QUESTION - a question to answer without stopping (\"what time is it\", \"how long left\", \"is that flight direct?\")\n\
        NOISE - not meant for the task (\"mm-hmm\", \"thanks\", \"ok\", \"oh I love this song\", talking to someone else in the room)";
    let messages = [
        json!({ "role": "system", "content": prompt }),
        json!({ "role": "user", "content": format!("Current task: {goal}\nThe user just said: {text}") }),
    ];
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let started = Instant::now();
    let answer = std::thread::scope(|s| {
        let h = s.spawn(|| {
            let quick = Opts { effort: Some("low"), quick: true };
            client.stream(&messages, &json!([]), quick, &cancel, &mut |_: Event| {}).map(|r| r.text.unwrap_or_default())
        });
        while !h.is_finished() {
            if started.elapsed() > limit {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        h.join().ok()?.ok()
    })?;
    let word = answer.trim().to_uppercase();
    let first = word.split(|c: char| !c.is_alphabetic()).find(|w| !w.is_empty())?.to_string();
    Some(match first.as_str() {
        "STOP" => Intent::Stop,
        "PAUSE" => Intent::Pause,
        "RESUME" => Intent::Resume,
        "STEER" => Intent::Steer,
        "QUEUE" => Intent::Queue,
        "REPLACE" => Intent::Replace,
        "QUESTION" => Intent::Side(Side::Other),
        "NOISE" => Intent::Noise,
        _ => return None,
    })
}

/// A side question answered by a separate light model call, with what the task is and where it stands; the task
/// itself goes on meanwhile. Short, in the user's language.
pub fn side_answer(client: &Client, goal: &str, progress: &str, question: &str, cancel: &std::sync::atomic::AtomicBool) -> anyhow::Result<String> {
    let prompt = "You are Foxy, a desktop assistant that is busy with a task on the user's PC. The user asks you something on the side. \
        Answer in one or two short sentences, in the user's language. If it is about the task, answer from the progress notes; never claim \
        something is done unless the notes say so. Plain text, no tools.";
    let messages = [
        json!({ "role": "system", "content": prompt }),
        json!({ "role": "user", "content": format!("The task: {goal}\nProgress so far: {progress}\n\nThe user asks: {question}") }),
    ];
    light(client, &messages, cancel)
}

/// One short model call without PC tools: its words (or the summary it gave with done).
fn light(client: &Client, messages: &[serde_json::Value], cancel: &std::sync::atomic::AtomicBool) -> anyhow::Result<String> {
    let r = client.stream(messages, &crate::tools::chat_schema(), Opts { effort: Some("low"), ..Default::default() }, cancel, &mut |_: Event| {})?;
    let done = r.tool_calls.iter().find(|c| c.name == "done").and_then(|c| c.arguments["summary"].as_str().map(str::to_string));
    Ok(done.or(r.text).unwrap_or_default().trim().to_string())
}

#[cfg(test)]
mod tests;
