//! Procedural memory: plans that worked before, so a repeat task starts from a known path instead of exploring.
//!
//! After a successful task a compact record is stored as one JSON file under `%LOCALAPPDATA%\Foxy\skills`: the app
//! (process and window class), the goal's keywords (English and French folded together, stopwords removed), and
//! the steps (tool, target as UIA role/name/AutomationId, intent). Before a new task, [`Skills::lookup`] finds the
//! best one or two by keyword overlap (cheap, no embeddings) and formats them as a short hint for the model.
//!
//! Typed text is never stored: `type_text`/`paste_text`/`set_value` values longer than 3 characters become
//! `<text>` unless they are a URL or a search query, and anything typed into a password field is always redacted.
//! At most [`MAX_RECORDS`] records are kept, least recently used first out; files are written atomically.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use foxy_core::{Element, clip};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Records kept on disk.
pub const MAX_RECORDS: usize = 200;
/// Steps kept per record.
const MAX_STEPS: usize = 25;
/// The hint given to the model stays under this many characters.
const MESSAGE_MAX: usize = 600;
const HEADER: &str = "Example plan that worked before (adapt it, don't follow blindly; run_workflow replays one step by \
step and stops where the screen differs; {1} is the value to pass in values):";
/// A request's value inside a workflow step.
pub const PARAM: &str = "{1}";
/// Past plans shown at most.
const SHOWN: usize = 2;
/// Lowest score for a plan to be shown (keyword overlap, plus a bonus for the same app).
const MIN_SCORE: f32 = 0.4;

/// One step of a plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub tool: String,
    /// The element acted on: `role "name" [AutomationId]`, or the app / window / folder for tools without one.
    pub target: String,
    /// The redacted argument: keys pressed, an app name, a URL, `<text>`…
    pub value: String,
    /// What the step was for, in the model's words.
    pub intent: String,
}

/// A plan that worked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skill {
    /// Process name without extension, lowercase ("excel", "notepad").
    pub process: String,
    pub window_class: String,
    /// Normalized goal keywords, sorted.
    pub keywords: Vec<String>,
    pub steps: Vec<Step>,
    pub success: bool,
    pub seconds: f32,
    /// Milliseconds since 1970.
    pub created: u64,
    pub last_used: u64,
    pub uses: u32,
}

impl Skill {
    /// A record of a finished task.
    pub fn new(goal: &str, process: &str, window_class: &str, steps: Vec<Step>, seconds: f32, success: bool) -> Skill {
        let now = now_ms();
        // A workflow's parameter: a value the request named ("firefox" in "make firefox my default browser")
        // becomes {1}, so the plan replays for another value.
        let folded_goal = fold(goal);
        let steps = steps
            .into_iter()
            .take(MAX_STEPS)
            .map(|mut s| {
                let v = s.value.trim_end_matches('\n');
                if v.chars().count() >= 3 && !v.starts_with('<') && !is_url(v) && folded_goal.contains(&fold(v)) {
                    s.value = s.value.replacen(v, PARAM, 1);
                }
                s
            })
            .collect();
        Skill {
            process: process_stem(process),
            window_class: window_class.to_string(),
            keywords: keywords(goal),
            steps,
            success,
            seconds,
            created: now,
            last_used: now,
            uses: 1,
        }
    }

    /// Stable id (also the workflow id): the same app and goal keywords replace the older record.
    pub fn id(&self) -> String {
        // FNV-1a, 64-bit: tiny and stable across Rust versions (unlike DefaultHasher).
        let key = format!("{}|{}", self.process, self.keywords.join(" "));
        let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        format!("{hash:016x}")
    }

    fn render(&self) -> String {
        let mut out = format!(
            "Workflow {} — task \"{}\" in {} ({} steps, {:.0} s):",
            &self.id()[..8],
            self.keywords.join(" "),
            if self.process.is_empty() { "?" } else { &self.process },
            self.steps.len(),
            self.seconds
        );
        for (i, s) in self.steps.iter().enumerate() {
            let mut line = format!("\n{}. {}", i + 1, s.tool);
            if !s.value.is_empty() {
                line.push_str(&format!(" {}", s.value.replace('\n', "\\n")));
            }
            if !s.target.is_empty() {
                line.push_str(&format!(" @ {}", s.target));
            }
            if !s.intent.is_empty() {
                line.push_str(&format!(" — {}", s.intent));
            }
            out.push_str(&line);
        }
        out
    }
}

/// "C:\...\EXCEL.EXE" -> "excel".
fn process_stem(process: &str) -> String {
    let name = process.rsplit(['\\', '/']).next().unwrap_or(process).to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Lowercase without accents, so French and English spellings compare.
fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'œ' => 'o',
            '\u{2019}' => '\'',
            other => other,
        })
        .collect()
}

/// Words that say nothing about the task, in English and French (accents already removed).
const STOPWORDS: &[&str] = &[
    "a", "an", "the", "to", "of", "in", "on", "at", "for", "and", "or", "with", "my", "me", "please", "can", "you",
    "could", "would", "will", "i", "it", "is", "are", "this", "that", "be", "your", "from", "by", "as", "into",
    "then", "now", "some", "up", "out", "pls", "hey", "hi", "foxy", "just", "also", "all", "there", "here", "its",
    "do", "go", "get", "about", "want", "need", "let", "lets", "us", "we", "he", "she", "they", "them", "him", "her",
    // French.
    "le", "la", "les", "un", "une", "des", "de", "du", "d", "l", "au", "aux", "et", "ou", "en", "dans", "sur",
    "pour", "avec", "mon", "ma", "mes", "ton", "ta", "tes", "son", "sa", "ses", "ce", "cet", "cette", "ces", "je",
    "tu", "il", "elle", "nous", "vous", "on", "qui", "que", "quoi", "est", "sont", "peux", "peut", "pouvez", "stp",
    "svp", "merci", "moi", "toi", "te", "se", "y", "ne", "pas", "puis", "ensuite", "apres", "veux", "voudrais",
    "fais", "faire", "mets", "mettre", "par", "c", "j", "s", "n", "qu", "leur", "leurs", "tout", "tous", "toute",
];

/// French words and English variants folded onto one English keyword.
const SYNONYMS: &[(&str, &[&str])] = &[
    ("open", &["ouvre", "ouvrir", "ouvrez", "lance", "lancer", "launch", "start", "demarre", "demarrer", "run"]),
    ("write", &["ecris", "ecrire", "ecrit", "tape", "taper", "type", "typing", "saisis", "saisir", "redige", "rediger"]),
    ("send", &["envoie", "envoyer", "envoi", "envoyez"]),
    ("save", &["enregistre", "enregistrer", "sauvegarde", "sauvegarder", "sauve"]),
    ("delete", &["supprime", "supprimer", "efface", "effacer", "remove", "erase"]),
    ("search", &["cherche", "chercher", "recherche", "rechercher", "find", "trouve", "trouver", "look"]),
    ("play", &["joue", "jouer", "lecture", "ecoute", "ecouter", "listen"]),
    ("close", &["ferme", "fermer", "quit", "quitte", "quitter"]),
    ("create", &["cree", "creer", "nouveau", "nouvelle", "new", "make", "add", "ajoute", "ajouter"]),
    ("copy", &["copie", "copier"]),
    ("move", &["deplace", "deplacer"]),
    ("rename", &["renomme", "renommer"]),
    ("file", &["fichier"]),
    ("folder", &["dossier", "repertoire", "directory"]),
    ("desktop", &["bureau"]),
    ("downloads", &["telechargement", "telechargements", "download"]),
    ("mail", &["email", "courriel", "e-mail", "mails", "emails"]),
    ("workbook", &["classeur"]),
    ("sheet", &["feuille", "onglet"]),
    ("slide", &["diapo", "diapositive"]),
    ("settings", &["parametre", "parametres", "reglage", "reglages", "options"]),
    ("dark", &["sombre"]),
    ("light", &["clair"]),
    ("music", &["musique", "song", "chanson"]),
    ("picture", &["image", "photo"]),
    ("sound", &["volume", "son"]),
    ("calculator", &["calculatrice", "calc"]),
    ("notepad", &["bloc"]),
    ("browser", &["navigateur"]),
    ("window", &["fenetre"]),
    ("enable", &["active", "activer", "allume", "allumer", "turn-on"]),
    ("disable", &["desactive", "desactiver", "eteins", "eteindre", "coupe", "couper"]),
    ("table", &["tableau"]),
    ("text", &["texte"]),
    ("poem", &["poeme"]),
    ("summary", &["resume"]),
    ("reply", &["reponds", "repondre", "answer"]),
    ("read", &["lis", "lire"]),
    ("show", &["montre", "montrer", "affiche", "afficher", "display"]),
];

fn canonical(word: &str) -> Option<&'static str> {
    SYNONYMS.iter().find(|(_, words)| words.contains(&word)).map(|(canon, _)| *canon).or_else(|| {
        SYNONYMS.iter().find(|(canon, _)| *canon == word).map(|(canon, _)| *canon)
    })
}

/// English and French plurals to singular: "files" -> "file", "foxes" -> "fox", "classes" -> "class"; "glass"
/// and short words stay.
fn singular(token: &str) -> Option<&str> {
    if ["xes", "ches", "shes", "sses"].iter().any(|e| token.ends_with(e)) {
        return token.strip_suffix("es");
    }
    token.strip_suffix('s').filter(|s| s.len() >= 4 && !s.ends_with('s'))
}

/// The task's keywords: lowercase, accents removed, stopwords dropped, French and English folded onto one word
/// ("ouvre le bloc-notes" -> open, notepad, note), plural "s" removed; sorted and unique.
pub fn keywords(text: &str) -> Vec<String> {
    let folded = fold(text);
    let mut out = BTreeSet::new();
    for token in folded.split(|c: char| !c.is_alphanumeric()) {
        if token.chars().count() < 2 || STOPWORDS.contains(&token) {
            continue;
        }
        let singular = singular(token);
        let word = canonical(token)
            .map(str::to_string)
            .or_else(|| singular.and_then(canonical).map(str::to_string))
            .unwrap_or_else(|| singular.unwrap_or(token).to_string());
        out.insert(word);
    }
    out.into_iter().collect()
}

/// A URL or bare address ("https://…", "www.x.fr", "youtube.com/results?…", "ms-settings:display").
fn is_url(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.contains(char::is_whitespace) {
        return false;
    }
    let lower = t.to_lowercase();
    if ["http://", "https://", "www.", "ms-settings:", "file:///"].iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    let host = lower.split(['/', '?', '#']).next().unwrap_or_default();
    let tld = host.rsplit('.').next().unwrap_or_default();
    host.contains('.')
        && !host.contains('@')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && (2..=6).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_alphabetic())
}

/// A search box or address bar (browsers, Start, Explorer, web search fields).
fn is_search_field(target: Option<&Element>) -> bool {
    target.is_some_and(|e| {
        let words = fold(&format!("{} {}", e.name, e.automation_id));
        ["search", "recherch", "query", "omnibox", "address", "adresse", "url"].iter().any(|w| words.contains(w))
            || e.automation_id == "q"
            || e.name.eq_ignore_ascii_case("q")
    })
}

/// Looks like private data even in a search box: an email address or a long number (phone, card, account).
fn looks_private(text: &str) -> bool {
    let digits = text.chars().filter(char::is_ascii_digit).count();
    (text.contains('@') && text.contains('.')) || digits >= 6
}

/// Typed text as stored: kept when short (≤ 3 characters), a URL or a search query; otherwise `<text>`. A final
/// Enter is kept, so the plan still shows that it was pressed. Password fields are always redacted.
pub fn redact(text: &str, target: Option<&Element>) -> String {
    let enter = if text.ends_with(['\n', '\r']) { "\n" } else { "" };
    let body = text.trim_end_matches(['\n', '\r']);
    let password = target.is_some_and(|e| e.password);
    let keep = !password
        && (body.chars().count() <= 3 || is_url(body) || (is_search_field(target) && !looks_private(body)));
    if keep { format!("{}{enter}", clip(body, 80)) } else { format!("<text>{enter}") }
}

/// Argument keys of the app tools whose values are content (kept out of the record).
const CONTENT_KEYS: &[&str] = &["text", "value", "values", "body", "subject", "find", "replace", "cc", "attachments"];

/// One step from a tool call, its target element (if any) and the model's intent line.
pub fn step(tool: &str, args: &Value, target: Option<&Element>, intent: &str) -> Step {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
    let element = target.map(|e| {
        let mut t = format!("{} \"{}\"", e.role, clip(&e.name, 40));
        if !e.automation_id.is_empty() {
            t.push_str(&format!(" [{}]", clip(&e.automation_id, 40)));
        }
        t
    });
    let (value, target_text) = match tool {
        "type_text" | "paste_text" => (redact(s("text"), target), None),
        "set_value" => {
            let v = match &args["value"] {
                Value::Number(n) => n.to_string(),
                other => other.as_str().unwrap_or_default().to_string(),
            };
            (redact(&v, target), None)
        }
        "press_keys" => (s("keys").to_string(), None),
        "launch_app" => (String::new(), Some(clip(s("name"), 80))),
        "focus_window" => (String::new(), Some(clip(s("title"), 60))),
        "scroll" => (args["amount"].to_string(), None),
        "wait" => (clip(s("until_text"), 40), None),
        "click" => {
            let mut v = String::new();
            if args["double"].as_bool() == Some(true) {
                v.push_str("double");
            }
            if let Some(b) = args["button"].as_str().filter(|b| *b != "left") {
                v.push_str(b);
            }
            (v, None)
        }
        _ => {
            // App tools and anything else: keep where it acts (paths, ranges), never what it writes.
            let mut parts = Vec::new();
            if let Some(map) = args.as_object() {
                for (k, v) in map {
                    let shown = if CONTENT_KEYS.contains(&k.as_str()) || (tool == "outlook_draft" && k == "to") {
                        "<text>".to_string()
                    } else {
                        clip(&v.as_str().map_or_else(|| v.to_string(), str::to_string), 60)
                    };
                    parts.push(format!("{k}={shown}"));
                }
            }
            (parts.join(" "), None)
        }
    };
    Step {
        tool: tool.to_string(),
        target: element.or(target_text).unwrap_or_default(),
        value,
        intent: clip(intent.trim(), 80),
    }
}

/// The skill store: one JSON file per plan in a folder.
pub struct Skills {
    dir: PathBuf,
}

impl Skills {
    /// The store in `%LOCALAPPDATA%\Foxy\skills`; None when that folder is unknown.
    pub fn open() -> Option<Skills> {
        let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
        Some(Skills::at(PathBuf::from(base).join("Foxy").join("skills")))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Skills {
        Skills { dir: dir.into() }
    }

    fn load(&self) -> Vec<(PathBuf, Skill)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| {
                let skill = serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?;
                Some((p, skill))
            })
            .collect()
    }

    fn path(&self, skill: &Skill) -> PathBuf {
        self.dir.join(format!("{}.json", skill.id()))
    }

    /// Write a record as is (atomically), then evict down to [`MAX_RECORDS`].
    fn put(&self, skill: &Skill) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        write_atomic(&self.path(skill), &serde_json::to_vec_pretty(skill)?)?;
        self.evict(MAX_RECORDS)
    }

    /// Store a finished task. Failed tasks and tasks without steps are not stored (returns false). The same app and
    /// goal keywords replace the older record, keeping its use count.
    pub fn record(&self, mut skill: Skill) -> Result<bool> {
        if !skill.success || skill.steps.is_empty() || skill.keywords.is_empty() {
            return Ok(false);
        }
        if let Ok(bytes) = std::fs::read(self.path(&skill))
            && let Ok(old) = serde_json::from_slice::<Skill>(&bytes)
        {
            skill.created = old.created;
            skill.uses = old.uses.saturating_add(1);
        }
        skill.last_used = now_ms();
        self.put(&skill)?;
        Ok(true)
    }

    /// Keep the `keep` most recently used records; delete the others.
    pub fn evict(&self, keep: usize) -> Result<()> {
        let mut all = self.load();
        if all.len() <= keep {
            return Ok(());
        }
        all.sort_by_key(|(_, s)| std::cmp::Reverse(s.last_used));
        for (path, _) in all.into_iter().skip(keep) {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    /// The best one or two past plans for this goal in the app in front, as a message under 600 characters; None
    /// when nothing is close enough. Plans shown count as used (they stay in the store longer).
    pub fn lookup(&self, goal: &str, process: &str, window_class: &str) -> Option<String> {
        let words = keywords(goal);
        if words.is_empty() {
            return None;
        }
        let process = process_stem(process);
        let mut scored: Vec<(f32, PathBuf, Skill)> = self
            .load()
            .into_iter()
            .filter(|(_, s)| s.success)
            .filter_map(|(p, s)| score(&words, &process, window_class, &s).map(|x| (x, p, s)))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.2.last_used.cmp(&a.2.last_used)));
        scored.truncate(SHOWN);
        if scored.is_empty() {
            return None;
        }
        let now = now_ms();
        for (_, path, skill) in &mut scored {
            skill.last_used = now;
            if let Ok(bytes) = serde_json::to_vec_pretty(&*skill) {
                let _ = write_atomic(path, &bytes);
            }
        }
        Some(message(scored.iter().map(|(_, _, s)| s)))
    }
}

impl Skills {
    /// The workflow whose id starts with `id` (8 characters are shown to the model).
    pub fn find(&self, id: &str) -> Option<Skill> {
        let id = id.trim().to_lowercase();
        if id.len() < 6 {
            return None;
        }
        self.load().into_iter().map(|(_, s)| s).find(|s| s.id().starts_with(&id))
    }
}

/// Why a workflow replay stops at a step.
#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// The step's control is not on the screen now.
    Missing(String),
    /// The step typed text that was not stored, or needs a value that wasn't given.
    NeedsText,
    /// A tool replay can't redo from the record (an app tool, a drawing).
    NotReplayable,
}

/// The parts of a stored target: role, name, automation id (`role "name" [aid]`).
fn parse_target(target: &str) -> Option<(String, String, String)> {
    let (role, rest) = target.split_once(" \"")?;
    let (name, rest) = rest.split_once('"')?;
    let aid = rest.trim().strip_prefix('[').and_then(|r| r.strip_suffix(']')).unwrap_or_default();
    Some((role.to_string(), name.to_string(), aid.to_string()))
}

/// The element of the screen a step's target names: the same role and name (and automation id when stored).
pub fn find_target<'a>(target: &str, scene: &'a foxy_core::Scene) -> Option<&'a Element> {
    let (role, name, aid) = parse_target(target)?;
    let same = |e: &&Element| e.role == role && (aid.is_empty() || e.automation_id == aid);
    let name = name.trim_end_matches('…');
    scene
        .elements
        .iter()
        .filter(same)
        .find(|e| e.name == name)
        .or_else(|| scene.elements.iter().filter(same).find(|e| !name.is_empty() && e.name.starts_with(name)))
}

/// The arguments to replay one step on the screen as it is now, or why it can't be replayed.
pub fn replay_args(step: &Step, scene: &foxy_core::Scene, value: Option<&str>) -> Result<Value, Stop> {
    let v = if step.value.contains(PARAM) {
        match value {
            Some(x) => step.value.replace(PARAM, x),
            None => return Err(Stop::NeedsText),
        }
    } else {
        step.value.clone()
    };
    let element = |args: &mut serde_json::Map<String, Value>| -> Result<(), Stop> {
        if parse_target(&step.target).is_some() {
            let e = find_target(&step.target, scene).ok_or_else(|| Stop::Missing(step.target.clone()))?;
            args.insert("id".into(), Value::from(e.id));
        }
        Ok(())
    };
    let mut args = serde_json::Map::new();
    match step.tool.as_str() {
        "launch_app" => {
            args.insert("name".into(), Value::from(step.target.clone()));
        }
        "focus_window" => {
            args.insert("title".into(), Value::from(step.target.clone()));
        }
        "press_keys" => {
            args.insert("keys".into(), Value::from(v));
        }
        "click" => {
            element(&mut args)?;
            if !args.contains_key("id") {
                return Err(Stop::NotReplayable);
            }
            if v.contains("double") {
                args.insert("count".into(), Value::from(2));
            }
            for b in ["right", "middle"] {
                if v.contains(b) {
                    args.insert("button".into(), Value::from(b));
                }
            }
        }
        "type_text" | "paste_text" | "set_value" => {
            if v.contains("<text>") {
                return Err(Stop::NeedsText);
            }
            element(&mut args)?;
            let submit = v.ends_with('\n');
            let key = if step.tool == "set_value" { "value" } else { "text" };
            args.insert(key.into(), Value::from(v.trim_end_matches('\n')));
            if submit && step.tool == "type_text" {
                args.insert("submit".into(), Value::from(true));
            }
        }
        "scroll" => {
            args.insert("amount".into(), serde_json::from_str::<Value>(&v).unwrap_or(Value::from(3)));
        }
        "wait" => {
            args.insert("until_text".into(), Value::from(v));
        }
        _ => return Err(Stop::NotReplayable),
    }
    Ok(Value::Object(args))
}

/// How well a past plan fits: keyword overlap (Jaccard), plus 0.25 for the same app and 0.05 for the same window
/// class. None below [`MIN_SCORE`] or with fewer than two shared keywords (one, when the goal has only one).
fn score(words: &[String], process: &str, window_class: &str, s: &Skill) -> Option<f32> {
    let shared = words.iter().filter(|w| s.keywords.contains(w)).count();
    let union = words.len() + s.keywords.len() - shared;
    if shared < 2.min(words.len()) || shared == 0 || union == 0 {
        return None;
    }
    let mut x = shared as f32 / union as f32;
    if !process.is_empty() && s.process == process {
        x += 0.25;
        if !window_class.is_empty() && s.window_class == window_class {
            x += 0.05;
        }
    }
    (x >= MIN_SCORE).then_some(x)
}

/// The hint for the model: the header, then each plan, cut to [`MESSAGE_MAX`] characters.
fn message<'a>(skills: impl Iterator<Item = &'a Skill>) -> String {
    let mut out = HEADER.to_string();
    for s in skills {
        out.push('\n');
        out.push_str(&s.render());
    }
    if out.chars().count() > MESSAGE_MAX {
        out = out.chars().take(MESSAGE_MAX - 1).collect::<String>() + "…";
    }
    out
}

/// Write to a temporary file next to `path`, then rename it over `path` (replacing it), so a crash never leaves a
/// half-written record.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store(name: &str) -> Skills {
        let d = std::env::temp_dir().join(format!("foxy-skills-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Skills::at(d)
    }

    fn el(role: &str, name: &str, aid: &str) -> Element {
        Element { role: role.into(), name: name.into(), automation_id: aid.into(), ..Default::default() }
    }

    fn notepad_plan() -> Vec<Step> {
        let editor = el("document", "Éditeur de texte", "RichEditD2DPT");
        vec![
            step("launch_app", &json!({ "name": "notepad" }), None, "open Notepad"),
            step("type_text", &json!({ "text": "Foxes run fast\n" }), Some(&editor), "write the haiku"),
            step("press_keys", &json!({ "keys": "ctrl+s" }), None, "save"),
        ]
    }

    #[test]
    fn keywords_fold_french_and_english() {
        assert_eq!(keywords("Open Notepad and write a haiku about foxes"), vec!["fox", "haiku", "notepad", "open", "write"]);
        assert_eq!(keywords("Ouvre le bloc-notes et écris un haïku"), vec!["haiku", "note", "notepad", "open", "write"]);
        assert_eq!(keywords("Supprime les fichiers du Bureau"), keywords("delete the files on the desktop"));
        assert_eq!(keywords("Envoie un e-mail à Kira"), vec!["kira", "mail", "send"]);
        assert_eq!(keywords("Active le mode sombre"), vec!["dark", "enable", "mode"]);
        assert_eq!(keywords("hi"), Vec::<String>::new());
        assert_eq!(keywords("press"), vec!["press"], "short words keep their s-less form only when long enough");
        assert_eq!(keywords("glass classes"), vec!["class", "glass"]);
    }

    #[test]
    fn typed_text_is_redacted() {
        let field = el("edit", "Message", "");
        assert_eq!(redact("my secret note", Some(&field)), "<text>");
        assert_eq!(redact("hunter2\n", Some(&field)), "<text>\n");
        assert_eq!(redact("ok\n", Some(&field)), "ok\n", "short texts are kept");
        assert_eq!(redact("12*7\n", None), "<text>\n");
        assert_eq!(redact("https://www.youtube.com/results?search_query=lofi\n", None), "https://www.youtube.com/results?search_query=lofi\n");
        assert_eq!(redact("youtube.com", None), "youtube.com");
        assert_eq!(redact("john@mail.com", None), "<text>", "an email address is not a URL");
        let search = el("edit", "Rechercher sur Google", "");
        assert_eq!(redact("lofi hip hop\n", Some(&search)), "lofi hip hop\n");
        assert_eq!(redact("4111 1111 1111 1111", Some(&search)), "<text>", "private data even in a search box");
        let address = el("edit", "Barre d'adresse et de recherche", "");
        assert_eq!(redact("météo paris", Some(&address)), "météo paris");
        let mut pw = el("edit", "Search password", "");
        pw.password = true;
        assert_eq!(redact("abc", Some(&pw)), "<text>", "password fields are always redacted");
        // set_value and app tools redact their content too.
        assert_eq!(step("set_value", &json!({ "id": 3, "value": "Dear Ann, about the contract" }), Some(&field), "").value, "<text>");
        assert_eq!(step("set_value", &json!({ "id": 3, "value": 40 }), None, "").value, "40");
        let draft = step("outlook_draft", &json!({ "to": "ann@x.com", "subject": "Salary", "body": "..." }), None, "");
        assert!(!draft.value.contains("ann@") && !draft.value.contains("Salary"), "{}", draft.value);
        let write = step("excel_write", &json!({ "start": "A1", "values": [["secret", 1]] }), None, "");
        assert!(write.value.contains("start=A1") && !write.value.contains("secret"), "{}", write.value);
    }

    #[test]
    fn stores_and_finds_a_plan() {
        let skills = store("lookup");
        let saved = Skill::new("Open Notepad and write a haiku about foxes", r"C:\Windows\notepad.exe", "Notepad", notepad_plan(), 9.4, true);
        assert!(skills.record(saved).unwrap());
        let files = std::fs::read_dir(&skills.dir).unwrap().count();
        assert_eq!(files, 1, "one file, no temporary left behind");

        // The same task in French, from the desktop, finds it.
        let hint = skills.lookup("ouvre le bloc-notes et écris un haïku sur les renards", "explorer.exe", "Progman").unwrap();
        assert!(hint.starts_with(HEADER), "{hint}");
        assert!(hint.contains("1. launch_app @ notepad — open Notepad"), "{hint}");
        assert!(hint.contains("2. type_text <text>\\n @ document \"Éditeur de texte\" [RichEditD2DPT] — write the haiku"), "{hint}");
        assert!(!hint.contains("Foxes run fast"), "typed text never comes back");
        assert!(hint.chars().count() <= MESSAGE_MAX);

        // Unrelated goals find nothing; failures are not stored.
        assert_eq!(skills.lookup("turn on bluetooth", "explorer.exe", ""), None);
        assert_eq!(skills.lookup("bonjour", "notepad.exe", ""), None);
        let failed = Skill::new("open calculator", "calc.exe", "", notepad_plan(), 3.0, false);
        assert!(!skills.record(failed).unwrap());

        // Recording the same app and goal again replaces the record and counts the use.
        let again = Skill::new("open notepad, write a haiku about foxes", "notepad.exe", "Notepad", notepad_plan(), 7.0, true);
        assert!(skills.record(again).unwrap());
        let all = skills.load();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].1.uses, 2);
        let _ = std::fs::remove_dir_all(&skills.dir);
    }

    #[test]
    fn the_same_app_ranks_first_and_hints_stay_short() {
        let skills = store("rank");
        let long: Vec<Step> = (0..25).map(|i| step("press_keys", &json!({ "keys": "tab" }), None, &format!("move to field number {i} of the long form"))).collect();
        skills.record(Skill::new("fill the expense form", "chrome.exe", "Chrome_WidgetWin_1", long.clone(), 30.0, true)).unwrap();
        skills.record(Skill::new("fill the expense form quickly", "msedge.exe", "Chrome_WidgetWin_1", long, 30.0, true)).unwrap();
        let hint = skills.lookup("fill the expense form", "msedge.exe", "Chrome_WidgetWin_1").unwrap();
        assert!(hint.contains("in msedge"), "{hint}");
        let first_task = hint.find("— task").unwrap();
        assert!(hint[first_task..].starts_with("— task \"expense fill form quickly\" in msedge"), "{hint}");
        assert!(hint.chars().count() <= MESSAGE_MAX, "{}", hint.chars().count());
        let _ = std::fs::remove_dir_all(&skills.dir);
    }

    #[test]
    fn evicts_the_least_recently_used() {
        let skills = store("evict");
        for i in 0..5u64 {
            let mut s = Skill::new(&format!("alpha{i} beta{i} gamma{i}"), "app.exe", "", notepad_plan(), 1.0, true);
            s.last_used = 1_000 + i;
            skills.put(&s).unwrap();
        }
        assert_eq!(skills.load().len(), 5);
        skills.evict(3).unwrap();
        let mut left: Vec<u64> = skills.load().into_iter().map(|(_, s)| s.last_used).collect();
        left.sort_unstable();
        assert_eq!(left, vec![1_002, 1_003, 1_004], "the two oldest are gone");
        // A lookup marks what it shows as used, so it survives the next eviction.
        assert!(skills.lookup("alpha0 beta0 gamma0", "app.exe", "").is_none(), "evicted");
        assert!(skills.lookup("alpha2 beta2 gamma2", "app.exe", "").is_some());
        skills.evict(1).unwrap();
        let kept = skills.load();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].1.keywords, keywords("alpha2 beta2 gamma2"));
        let _ = std::fs::remove_dir_all(&skills.dir);
    }

    #[test]
    fn scoring_needs_real_overlap() {
        let s = Skill::new("open notepad write haiku", "notepad.exe", "Notepad", notepad_plan(), 1.0, true);
        assert!(score(&keywords("open notepad"), "explorer", "", &s).is_some());
        assert!(score(&keywords("open word"), "explorer", "", &s).is_none(), "one shared word is not enough");
        let same_app = score(&keywords("write haiku"), "notepad", "Notepad", &s).unwrap();
        let other_app = score(&keywords("write haiku"), "winword", "", &s).unwrap_or(0.0);
        assert!(same_app > other_app);
        assert_eq!(process_stem(r"C:\Program Files\Microsoft Office\EXCEL.EXE"), "excel");
    }

    #[test]
    fn workflows_take_the_requests_value_and_replay_stops_where_the_screen_differs() {
        let search = Element { id: 7, role: "Edit".into(), name: "Search apps".into(), runtime_id: "1".into(), ..Default::default() };
        let plan = vec![
            Step { tool: "launch_app".into(), target: "ms-settings:defaultapps".into(), value: String::new(), intent: String::new() },
            step("type_text", &serde_json::json!({ "text": "firefox\n" }), Some(&search), ""),
            Step { tool: "click".into(), target: "Button \"Set default\"".into(), value: String::new(), intent: String::new() },
        ];
        let skill = Skill::new("make firefox my default browser", "SystemSettings.exe", "", plan, 9.0, true);
        assert_eq!(skill.steps[1].value, "{1}\n", "the request's value is the parameter");
        let mut scene = foxy_core::Scene { elements: vec![search.clone()], ..Default::default() };
        assert_eq!(replay_args(&skill.steps[0], &scene, None).unwrap()["name"], "ms-settings:defaultapps");
        let typed = replay_args(&skill.steps[1], &scene, Some("chrome")).unwrap();
        assert_eq!((typed["id"].as_u64(), typed["text"].as_str(), typed["submit"].as_bool()), (Some(7), Some("chrome"), Some(true)));
        assert_eq!(replay_args(&skill.steps[1], &scene, None), Err(Stop::NeedsText), "no value given: hand back");
        // The button isn't on this screen: stop and hand back rather than click something else.
        assert_eq!(replay_args(&skill.steps[2], &scene, None), Err(Stop::Missing("Button \"Set default\"".into())));
        scene.elements.push(Element { id: 9, role: "Button".into(), name: "Set default".into(), ..Default::default() });
        assert_eq!(replay_args(&skill.steps[2], &scene, None).unwrap()["id"], 9);
        let redacted = Step { tool: "type_text".into(), target: String::new(), value: "<text>".into(), intent: String::new() };
        assert_eq!(replay_args(&redacted, &scene, Some("x")), Err(Stop::NeedsText), "typed text is never stored, so never replayed");
    }
}
