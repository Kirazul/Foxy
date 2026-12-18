//! Learning from experience: Foxy remembers what went wrong and what worked, per app, and uses it next time.
//!
//! **Signals** are collected during a task for free, with no model call ([`begin`], [`action`], [`round`],
//! [`said`], [`finish`]): tool errors, actions that changed nothing, retries of the same step, UI Automation clicks
//! that did nothing (the real mouse then worked), typing that didn't land as typed, the watchdog's stalls, the user
//! stopping Foxy or taking over, the user correcting Foxy ("no, the other one") or asking the same thing again, and
//! success with its step count.
//!
//! From them, without a model:
//! - **lessons** per app with their condition (the request's procedure words): a failure warning ("didn't work
//!   before: …"), a trick (a step that failed, then another one that worked on the same control);
//! - **element routes**: controls that ignore UI Automation in an app are clicked with the real mouse next time,
//!   across tasks (see `agent::shared::click_route`);
//! - **preferences** from corrections that name an app ("no, with Firefox").
//!
//! **Reflection** (one short model call) runs only for failed or unusually long tasks, after the task, while Foxy is
//! idle ([`reflect_pending`]): it turns the compact, redacted trajectory into a few lessons ("in X when Y, do Z /
//! don't do W, because …").
//!
//! **Hygiene**: only procedures are stored, never typed text, keys typed, addresses, numbers or names: every stored
//! text goes through [`clean`], and a request's words are kept only when the built-in knowledge knows them (so a
//! person's name or a private word never enters the memory). Lessons with the same meaning are merged and counted;
//! a newer success removes the older failure warnings it contradicts; unused items decay (half-life
//! [`HALF_LIFE_DAYS`]) and the store has caps. Everything is one readable JSON file,
//! `%LOCALAPPDATA%\Foxy\experience.json`, exported as text by `foxy learned`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use foxy_core::{Element, clip};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Weight halves every this many days without use.
pub const HALF_LIFE_DAYS: f32 = 30.0;
/// Items unused this long are dropped whatever their count.
const MAX_AGE_DAYS: f32 = 120.0;
/// Items whose decayed weight falls below this are dropped.
const MIN_WEIGHT: f32 = 0.2;
const MAX_LESSONS: usize = 300;
const MAX_ROUTES: usize = 300;
const MAX_EPISODES: usize = 60;
/// Lessons shown at the start of a task, and per app.
const SHOWN: usize = 4;
/// A task this many times longer than the usual one for its kind is worth a reflection.
const LONG_FACTOR: f32 = 2.0;

/// What kind of lesson.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Something that didn't work for this kind of request.
    Warning,
    /// A step that worked after another failed.
    Trick,
    /// What the user prefers (an app for a job).
    Preference,
    /// A reflection's lesson.
    Insight,
}

/// One lesson.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lesson {
    pub kind: Kind,
    /// Process stem ("notepad", "chrome"), or "" for any app.
    pub app: String,
    /// The condition: procedure words of the requests it came from.
    pub when: Vec<String>,
    pub text: String,
    /// Times seen (confidence).
    pub count: u32,
    pub first: u64,
    pub last: u64,
    /// "signals" or "reflection".
    pub source: String,
}

/// A control that ignores UI Automation in an app: the real mouse is used for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RouteNote {
    pub app: String,
    /// `role|name|automation id`.
    pub element: String,
    pub route: String,
    pub count: u32,
    pub last: u64,
}

/// A finished task, compact and redacted: what reflection reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    pub when: Vec<String>,
    pub app: String,
    pub success: bool,
    pub steps: usize,
    pub seconds: f32,
    pub tokens: u64,
    pub signals: Vec<String>,
    pub trajectory: Vec<String>,
    pub at: u64,
    #[serde(default)]
    pub reflected: bool,
}

/// Everything learned.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    #[serde(default)]
    pub lessons: Vec<Lesson>,
    #[serde(default)]
    pub routes: Vec<RouteNote>,
    #[serde(default)]
    pub episodes: Vec<Episode>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn age_days(then: u64, now: u64) -> f32 {
    now.saturating_sub(then) as f32 / 86_400_000.0
}

/// "C:\…\EXCEL.EXE" -> "excel".
pub fn app_stem(process: &str) -> String {
    let name = process.rsplit(['\\', '/']).next().unwrap_or(process).to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

// ---------------------------------------------------------------- privacy

/// Text made safe to store: email addresses, web addresses' paths and queries, numbers of 3+ digits and quoted
/// text are removed, and it is clipped. Applied to everything stored.
pub fn clean(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut quoted = false;
    for raw in text.split_whitespace() {
        let w = raw.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')'));
        let opens = w.starts_with(['"', '«', '“']);
        let closes = w.ends_with(['"', '»', '”']) && w.chars().count() > 1;
        if quoted || opens {
            quoted = !(closes || (opens && w.chars().filter(|c| matches!(c, '"' | '“' | '”' | '«' | '»')).count() >= 2));
            if !out.ends_with("<text>") {
                out.push_str(" <text>");
            }
            continue;
        }
        let piece = if w.contains('@') && w.contains('.') {
            "<address>".to_string()
        } else if let Some(host) = w.strip_prefix("https://").or_else(|| w.strip_prefix("http://")) {
            host.split(['/', '?', '#']).next().unwrap_or_default().to_string()
        } else if w.chars().filter(char::is_ascii_digit).count() >= 3 {
            "<number>".to_string()
        } else {
            raw.to_string()
        };
        out.push(' ');
        out.push_str(&piece);
    }
    clip(out.trim(), max)
}

/// The words of a request worth keeping as a condition: procedure words the built-in knowledge knows (so names
/// and private words are dropped), without numbers.
pub fn procedure_words(goal: &str) -> Vec<String> {
    let index = crate::knowledge::index();
    let set: BTreeSet<String> = crate::knowledge::search::words(goal)
        .into_iter()
        .filter(|w| !w.chars().any(|c| c.is_ascii_digit()) && w.chars().count() >= 3 && index.knows_word(w))
        .collect();
    set.into_iter().take(10).collect()
}

/// A control as stored: role and name for buttons, menus, tabs and the like; only the role for content (list
/// items, text, documents, cells), whose names can be personal (a mail's subject, a contact).
pub fn control_label(e: &Element) -> String {
    const CONTROLS: &[&str] = &[
        "button", "menuitem", "menu item", "tabitem", "tab item", "checkbox", "check box", "radiobutton", "radio button",
        "combobox", "combo box", "splitbutton", "split button", "hyperlink", "link", "menubar", "toolbar", "slider",
        "togglebutton", "edit", "spinner",
    ];
    let role = e.role.to_lowercase();
    let named = CONTROLS.contains(&role.as_str()) && !crate::knowledge::web::looks_private(&e.name) && !e.password;
    if named && !e.name.trim().is_empty() {
        format!("{} \"{}\"", e.role, clean(&e.name, 40).replace("<text>", "").trim())
    } else {
        e.role.clone()
    }
}

fn element_key(e: &Element) -> String {
    let name = if crate::knowledge::web::looks_private(&e.name) { String::new() } else { clip(&e.name, 60) };
    format!("{}|{}|{}", e.role, name, clip(&e.automation_id, 60))
}

// ---------------------------------------------------------------- the running task

#[derive(Clone, Debug, Default)]
struct Act {
    tool: String,
    target: String,
    app: String,
    ok: bool,
    /// The action's result: "verified", "unverified", "no effect", "error: …", "mismatch".
    effect: String,
}

#[derive(Default)]
struct Trace {
    goal_words: Vec<String>,
    acts: Vec<Act>,
    /// Index of the first action of the current round.
    round_start: usize,
    signals: Vec<String>,
    correction: bool,
    repeated: bool,
    preference: Option<(String, String)>,
    /// UI Automation clicks of this round: (app, element key, label).
    uia: Vec<(String, String)>,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);
/// A task is running (reflection waits).
static BUSY: AtomicBool = AtomicBool::new(false);

fn with_trace(f: impl FnOnce(&mut Trace)) {
    if let Ok(mut t) = TRACE.lock()
        && let Some(t) = t.as_mut()
    {
        f(t);
    }
}

/// Words that say the user is correcting Foxy, at the start of a message.
const CORRECTIONS: &[&str] = &[
    "no ", "no,", "nope", "wrong", "that's wrong", "not that", "the other", "non ", "non,", "pas ça", "pas celui",
    "l'autre", "c'est faux", "nein", "falsch", "nicht das", "das andere", "no es", "eso no", "el otro", "la otra",
    "incorrecto", "لا ", "لا،", "خطأ", "ليس هذا",
];

pub fn is_correction(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    CORRECTIONS.iter().any(|c| t.starts_with(c) || (c.len() > 4 && t.contains(c)))
}

/// An app the user names in a correction ("no, with Firefox"), as (family, app name).
fn named_app(text: &str) -> Option<(String, String)> {
    let lower = text.to_lowercase();
    const KNOWN: &[(&str, &str, &str)] = &[
        ("firefox", "web browser", "Firefox"),
        ("chrome", "web browser", "Chrome"),
        ("edge", "web browser", "Edge"),
        ("brave", "web browser", "Brave"),
        ("opera", "web browser", "Opera"),
        ("outlook", "email", "Outlook"),
        ("gmail", "email", "Gmail"),
        ("thunderbird", "email", "Thunderbird"),
        ("spotify", "music", "Spotify"),
        ("vlc", "video player", "VLC"),
        ("notepad++", "text editor", "Notepad++"),
        ("bloc-notes", "text editor", "Notepad"),
        ("notepad", "text editor", "Notepad"),
        ("vs code", "code editor", "VS Code"),
        ("word", "documents", "Word"),
        ("libreoffice", "documents", "LibreOffice"),
        ("teams", "chat", "Teams"),
        ("discord", "chat", "Discord"),
        ("whatsapp", "chat", "WhatsApp"),
    ];
    KNOWN
        .iter()
        .find(|(k, _, _)| lower.split(|c: char| !c.is_alphanumeric() && c != '+' && c != '-').any(|w| w == *k) || (k.contains(' ') && lower.contains(k)))
        .map(|(_, family, name)| (family.to_string(), name.to_string()))
}

/// A task starts. `earlier`: this conversation's earlier turns (request, answer).
pub fn begin(goal: &str, earlier: &[(String, String)]) {
    BUSY.store(true, Ordering::SeqCst);
    let words = procedure_words(goal);
    let mut t = Trace { goal_words: words.clone(), ..Default::default() };
    if is_correction(goal) {
        t.correction = true;
        t.signals.push("the user corrected the previous answer".into());
        t.preference = named_app(goal);
    }
    if let Some((last, _)) = earlier.last() {
        let before = procedure_words(last);
        let shared = before.iter().filter(|w| words.contains(w)).count();
        if !words.is_empty() && shared * 10 >= words.len().max(before.len()) * 8 {
            t.repeated = true;
            t.signals.push("the user asked the same thing again".into());
        }
    }
    if let Ok(mut g) = TRACE.lock() {
        *g = Some(t);
    }
}

/// One action ran. `result`: its result text, or the error.
pub fn action(tool: &str, target: Option<&Element>, process: &str, result: &Result<String, String>) {
    with_trace(|t| {
        let label = target.map(control_label).unwrap_or_default();
        let effect = match result {
            Err(e) => format!("error: {}", clean(e, 80)),
            Ok(r) if r.contains("but the field shows") || r.contains("didn't change") || r.contains("field changed to") => {
                "mismatch".into()
            }
            Ok(r) if r.contains("verified") && !r.contains("unverified") => "verified".into(),
            Ok(_) => "unverified".into(),
        };
        if let Some(prev) = t.acts.last()
            && prev.tool == tool
            && prev.target == label
            && !prev.ok
        {
            t.signals.push(format!("retried {tool}"));
        }
        if effect == "mismatch" {
            t.signals.push("typing didn't land as typed".into());
        }
        t.acts.push(Act { tool: tool.into(), target: label, app: app_stem(process), ok: result.is_ok() && effect != "mismatch", effect });
    });
}

/// A UI Automation click ran on `e` in `process` (to learn, at the end of the round, whether it did anything).
pub fn uia_clicked(process: &str, e: &Element) {
    with_trace(|t| t.uia.push((app_stem(process), element_key(e))));
}

/// Fault injection for the end-to-end check of route learning: `FOXY_TEST_UIA_NOOP=<app>|<control name>` makes UI
/// Automation clicks on that control report success and do nothing (as some controls really do).
pub fn injected_noop(process: &str, e: &Element) -> bool {
    std::env::var("FOXY_TEST_UIA_NOOP").ok().and_then(|v| v.split_once('|').map(|(a, n)| (a.trim().to_lowercase(), n.trim().to_lowercase()))).is_some_and(
        |(app, name)| app == app_stem(process) && !name.is_empty() && e.name.to_lowercase() == name,
    )
}

/// A UI Automation click failed outright: the control needs the real mouse.
pub fn uia_failed(process: &str, e: &Element) {
    with_trace(|t| t.signals.push("a UI Automation click failed; the real mouse was used".into()));
    note_route(&app_stem(process), &element_key(e));
}

/// A round of actions ended; `unchanged`: nothing changed on screen.
pub fn round(unchanged: bool) {
    let mut ignored = Vec::new();
    with_trace(|t| {
        if unchanged {
            for a in &mut t.acts[t.round_start..] {
                if a.ok && a.effect != "verified" {
                    a.ok = false;
                    a.effect = "no effect".into();
                }
            }
            t.signals.push("a round of actions changed nothing".into());
            ignored = std::mem::take(&mut t.uia);
        }
        t.uia.clear();
        t.round_start = t.acts.len();
    });
    for (app, key) in ignored {
        note_route(&app, &key);
    }
}

/// The user said something during the task.
pub fn said(text: &str) {
    with_trace(|t| {
        if is_correction(text) {
            t.correction = true;
            t.signals.push("the user corrected Foxy during the task".into());
            if let Some(p) = named_app(text) {
                t.preference = Some(p);
            }
        }
    });
}

/// How a task ended, for learning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Success,
    /// Foxy gave up, ran out of steps or the watchdog stopped it.
    Failed,
    /// The user stopped Foxy or took over.
    Stopped,
    /// The model or the network failed: nothing to learn about the PC.
    Error,
}

/// A task ended: lessons, routes and the episode are stored. Returns the signals seen.
pub fn finish(end: End, steps: usize, seconds: f32, tokens: u64, stalled: bool) -> Vec<String> {
    BUSY.store(false, Ordering::SeqCst);
    let Some(mut t) = TRACE.lock().ok().and_then(|mut g| g.take()) else { return Vec::new() };
    if stalled {
        t.signals.push("the watchdog stopped a stalled step".into());
    }
    if end == End::Stopped {
        t.signals.push("the user stopped Foxy or took over".into());
    }
    let errors = t.acts.iter().filter(|a| a.effect.starts_with("error")).count();
    if errors > 0 {
        t.signals.push(format!("{errors} tool error(s)"));
    }
    if end == End::Error {
        return t.signals;
    }
    let Some(store) = Store::open() else { return t.signals };
    let _ = store.update(|m| learn_from(m, &t, end, steps, seconds, tokens, now_ms()));
    t.signals
}

fn note_route(app: &str, element: &str) {
    if let Some(store) = Store::open() {
        let _ = store.update(|m| m.note_route(app, element, now_ms()));
    }
}

/// The deterministic part of learning (no model): pure, for tests.
fn learn_from(m: &mut Memory, t: &Trace, end: End, steps: usize, seconds: f32, tokens: u64, now: u64) {
    let app = t.acts.iter().rev().map(|a| a.app.clone()).find(|a| !a.is_empty()).unwrap_or_default();
    let when = t.goal_words.clone();
    // Tricks: a failed step, then another way that worked on the same control.
    if end == End::Success {
        for w in t.acts.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if !a.ok && b.ok && a.tool != b.tool && !a.target.is_empty() && a.target == b.target && b.effect == "verified" {
                let text = format!("for {}, {} {}; {} worked", a.target, a.tool, if a.effect == "no effect" { "did nothing" } else { "failed" }, b.tool);
                m.add(Kind::Trick, &a.app, &when, &text, "signals", now);
            }
        }
        // A newer success overrides older failure warnings for the same kind of request.
        m.lessons.retain(|l| !(l.kind == Kind::Warning && l.app == app && overlap(&l.when, &when) >= 0.6));
    }
    if end == End::Failed && !when.is_empty() {
        let failed: Vec<String> =
            t.acts.iter().filter(|a| !a.ok).take(3).map(|a| format!("{} {} ({})", a.tool, a.target, a.effect)).collect();
        let what = if failed.is_empty() { "the plan".to_string() } else { failed.join("; ") };
        let text = format!("didn't work before: {what}; try another way");
        m.add(Kind::Warning, &app, &when, &text, "signals", now);
    }
    if let Some((family, name)) = &t.preference {
        m.add(Kind::Preference, "", &[], &format!("the user prefers {name} as their {family}"), "signals", now);
    }
    let trajectory = t
        .acts
        .iter()
        .take(30)
        .map(|a| clean(&format!("{} {} in {}: {}", a.tool, a.target, if a.app.is_empty() { "?" } else { &a.app }, a.effect), 140))
        .collect();
    m.episodes.push(Episode {
        when,
        app,
        success: end == End::Success,
        steps,
        seconds,
        tokens,
        signals: t.signals.clone(),
        trajectory,
        at: now,
        reflected: false,
    });
    m.tidy(now);
}

fn overlap(a: &[String], b: &[String]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.iter().filter(|w| b.contains(w)).count();
    shared as f32 / a.len().min(b.len()) as f32
}

/// Words of a lesson's text, for "same meaning".
fn meaning(text: &str) -> BTreeSet<String> {
    crate::knowledge::search::words(text).into_iter().collect()
}

impl Memory {
    /// Adds a lesson, or counts it again when one with the same meaning exists (same kind and app, and 80% of the
    /// same words).
    pub fn add(&mut self, kind: Kind, app: &str, when: &[String], text: &str, source: &str, now: u64) {
        let text = clean(text, 240);
        if text.is_empty() {
            return;
        }
        let m = meaning(&text);
        if let Some(l) = self.lessons.iter_mut().find(|l| {
            let lm = meaning(&l.text);
            let shared = lm.intersection(&m).count();
            l.kind == kind && l.app == app && shared * 10 >= lm.len().max(m.len()) * 8
        }) {
            l.count = l.count.saturating_add(1);
            l.last = now;
            for w in when {
                if !l.when.contains(w) && l.when.len() < 12 {
                    l.when.push(w.clone());
                }
            }
            return;
        }
        self.lessons.push(Lesson {
            kind,
            app: app.to_string(),
            when: when.to_vec(),
            text,
            count: 1,
            first: now,
            last: now,
            source: source.to_string(),
        });
    }

    fn note_route(&mut self, app: &str, element: &str, now: u64) {
        match self.routes.iter_mut().find(|r| r.app == app && r.element == element) {
            Some(r) => {
                r.count = r.count.saturating_add(1);
                r.last = now;
            }
            None => self.routes.push(RouteNote { app: app.into(), element: element.into(), route: "mouse".into(), count: 1, last: now }),
        }
        self.tidy(now);
    }

    /// Decay and caps: items whose weight (count halved every [`HALF_LIFE_DAYS`] unused) is below [`MIN_WEIGHT`] or
    /// unused for [`MAX_AGE_DAYS`] are dropped; then the weakest beyond the caps.
    pub fn tidy(&mut self, now: u64) {
        let weight = |count: u32, last: u64| count as f32 * 0.5f32.powf(age_days(last, now) / HALF_LIFE_DAYS);
        let alive = |count: u32, last: u64| weight(count, last) >= MIN_WEIGHT && age_days(last, now) <= MAX_AGE_DAYS;
        self.lessons.retain(|l| alive(l.count, l.last));
        self.routes.retain(|r| alive(r.count, r.last));
        self.lessons.sort_by(|a, b| weight(b.count, b.last).total_cmp(&weight(a.count, a.last)));
        self.lessons.truncate(MAX_LESSONS);
        self.routes.sort_by(|a, b| weight(b.count, b.last).total_cmp(&weight(a.count, a.last)));
        self.routes.truncate(MAX_ROUTES);
        if self.episodes.len() > MAX_EPISODES {
            let cut = self.episodes.len() - MAX_EPISODES;
            self.episodes.drain(..cut);
        }
    }

    /// Lessons for a request (by its procedure words) in any app, best first.
    pub fn for_goal(&self, goal: &str) -> Vec<&Lesson> {
        let words = procedure_words(goal);
        let mut found: Vec<(f32, &Lesson)> = self
            .lessons
            .iter()
            .filter_map(|l| match l.kind {
                Kind::Preference => Some((0.5, l)),
                _ => {
                    let o = overlap(&l.when, &words);
                    (o >= 0.5 && !words.is_empty()).then_some((o + 0.1 * l.count.min(5) as f32, l))
                }
            })
            .collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.into_iter().take(SHOWN).map(|(_, l)| l).collect()
    }

    /// Tricks and warnings for an app (shown when it first comes in front).
    pub fn for_app(&self, process: &str, goal: &str) -> Vec<&Lesson> {
        let app = app_stem(process);
        let words = procedure_words(goal);
        let mut found: Vec<&Lesson> = self
            .lessons
            .iter()
            .filter(|l| !app.is_empty() && l.app == app && l.kind != Kind::Preference)
            .filter(|l| l.kind == Kind::Trick || l.kind == Kind::Insight || overlap(&l.when, &words) >= 0.5)
            .collect();
        found.sort_by_key(|l| std::cmp::Reverse(l.count));
        found.truncate(SHOWN);
        found
    }

    /// True when this control in this app ignored UI Automation before.
    pub fn needs_mouse(&self, process: &str, e: &Element) -> bool {
        let (app, key) = (app_stem(process), element_key(e));
        self.routes.iter().any(|r| r.app == app && r.element == key && r.route == "mouse")
    }

    /// Everything learned, as readable text (`foxy learned`).
    pub fn export(&self) -> String {
        let mut out = String::new();
        if self.lessons.is_empty() && self.routes.is_empty() {
            return "Foxy hasn't learned anything yet.".into();
        }
        for (i, l) in self.lessons.iter().enumerate() {
            let app = if l.app.is_empty() { "any app".to_string() } else { l.app.clone() };
            let when = if l.when.is_empty() { String::new() } else { format!(" when asked about: {}", l.when.join(" ")) };
            out.push_str(&format!("{}. [{:?}, {app}, seen {}x, from {}]{when}\n   {}\n", i + 1, l.kind, l.count, l.source, l.text));
        }
        if !self.routes.is_empty() {
            out.push_str("\nControls clicked with the real mouse (they ignore UI Automation):\n");
            for r in &self.routes {
                out.push_str(&format!("- {}: {} (seen {}x)\n", r.app, r.element.replace('|', " "), r.count));
            }
        }
        out.push_str(&format!("\n{} recent task(s) remembered for reflection.\n", self.episodes.len()));
        out
    }
}

fn render(lessons: &[&Lesson]) -> String {
    lessons
        .iter()
        .map(|l| {
            let app = if l.app.is_empty() { String::new() } else { format!("In {}: ", l.app) };
            let seen = if l.count > 1 { format!(" (seen {} times)", l.count) } else { String::new() };
            format!("- {app}{}{seen}", l.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------- the store

/// The memory file.
pub struct Store {
    path: PathBuf,
}

/// Serializes read-modify-write of the file within this process.
static FILE: Mutex<()> = Mutex::new(());

impl Store {
    /// `%LOCALAPPDATA%\Foxy\experience.json` (`FOXY_EXPERIENCE` overrides the path; `FOXY_LEARN=0` turns
    /// learning off).
    pub fn open() -> Option<Store> {
        if std::env::var("FOXY_LEARN").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no")) {
            return None;
        }
        if let Some(p) = std::env::var_os("FOXY_EXPERIENCE").filter(|v| !v.is_empty()) {
            return Some(Store { path: PathBuf::from(p) });
        }
        let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
        Some(Store { path: PathBuf::from(base).join("Foxy").join("experience.json") })
    }

    pub fn at(path: impl Into<PathBuf>) -> Store {
        Store { path: path.into() }
    }

    pub fn load(&self) -> Memory {
        std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Changes the memory on disk (atomically).
    pub fn update(&self, f: impl FnOnce(&mut Memory)) -> anyhow::Result<()> {
        let _g = FILE.lock().unwrap_or_else(|p| p.into_inner());
        let mut m = self.load();
        f(&mut m);
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&m)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Forgets lesson number `n` (1-based, as `export` numbers them), or everything with `None`.
    pub fn forget(&self, n: Option<usize>) -> anyhow::Result<bool> {
        let mut found = false;
        self.update(|m| match n {
            None => {
                found = true;
                *m = Memory::default();
            }
            Some(n) if n >= 1 && n <= m.lessons.len() => {
                found = true;
                m.lessons.remove(n - 1);
            }
            Some(_) => {}
        })?;
        Ok(found)
    }
}

/// Memory loaded once per task (the agent asks several times).
static CACHE: Mutex<Option<(Instant, Memory)>> = Mutex::new(None);

fn memory() -> Memory {
    // Unit tests never read the user's own memory.
    if cfg!(test) {
        return Memory::default();
    }
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, m)) = c.as_ref()
        && at.elapsed().as_secs() < 5
    {
        return m.clone();
    }
    let m = Store::open().map(|s| s.load()).unwrap_or_default();
    *c = Some((Instant::now(), m.clone()));
    m
}

/// The experience message for a request's first turn, or None.
pub fn for_task(goal: &str) -> Option<String> {
    let m = memory();
    let found = m.for_goal(goal);
    (!found.is_empty()).then(|| format!("Foxy's past experience (lessons from earlier tasks):\n{}", render(&found)))
}

/// Lessons for the app now in front, once per task (`sent` holds the apps already done).
pub fn for_app(process: &str, goal: &str, sent: &mut BTreeSet<String>) -> Option<String> {
    let app = app_stem(process);
    if app.is_empty() || !sent.insert(app.clone()) {
        return None;
    }
    let m = memory();
    let found = m.for_app(process, goal);
    (!found.is_empty()).then(|| format!("Foxy's past experience in {app}:\n{}", render(&found)))
}

/// True when a control in this app ignored UI Automation in an earlier task.
pub fn needs_mouse(process: &str, e: &Element) -> bool {
    memory().needs_mouse(process, e)
}

// ---------------------------------------------------------------- reflection

const REFLECT: &str = "You review how a Windows computer-use agent did on one task and write short, reusable lessons \
for next time. You get the request's procedure words, the app, the outcome, the signals and the steps (typed text \
and personal data were removed). Reply with JSON only: {\"lessons\": [{\"app\": \"<process name or empty>\", \
\"when\": \"<condition in a few words>\", \"do\": \"<what to do>\", \"dont\": \"<what to avoid, or empty>\", \"why\": \
\"<short reason>\"}]}. At most 3 lessons, each under 30 words, about procedures only (menus, settings pages, \
shortcuts, which control or route works). No names, no text the user typed, nothing about the user. If there is \
nothing useful to learn, reply {\"lessons\": []}.";

/// Episodes worth a reflection: failed ones, and successful ones at least [`LONG_FACTOR`] times longer than the
/// usual successful run for the same kind of request (12 steps when there is none to compare).
fn worth_reflecting(m: &Memory) -> Vec<usize> {
    m.episodes
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.reflected && !e.trajectory.is_empty())
        .filter(|(i, e)| {
            if !e.success {
                return !e.signals.iter().any(|s| s.contains("stopped Foxy"));
            }
            let mut usual: Vec<usize> = m
                .episodes
                .iter()
                .enumerate()
                .filter(|(j, o)| j != i && o.success && o.app == e.app && overlap(&o.when, &e.when) >= 0.6)
                .map(|(_, o)| o.steps)
                .collect();
            usual.sort_unstable();
            let median = usual.get(usual.len() / 2).copied().unwrap_or(6);
            e.steps as f32 >= median as f32 * LONG_FACTOR && e.steps >= 6
        })
        .map(|(i, _)| i)
        .collect()
}

/// Lessons from a reflection's JSON reply.
pub fn parse_reflection(reply: &str) -> Vec<(String, String)> {
    let start = reply.find('{').unwrap_or(0);
    let end = reply.rfind('}').map_or(reply.len(), |e| e + 1);
    let Ok(v) = serde_json::from_str::<Value>(reply.get(start..end).unwrap_or_default()) else { return Vec::new() };
    v["lessons"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .filter_map(|l| {
            let s = |k: &str| l[k].as_str().unwrap_or_default().trim().to_string();
            let (when, do_, dont, why) = (s("when"), s("do"), s("dont"), s("why"));
            if do_.is_empty() && dont.is_empty() {
                return None;
            }
            let mut text = String::new();
            if !when.is_empty() {
                text.push_str(&format!("when {when}: "));
            }
            if !do_.is_empty() {
                text.push_str(&format!("do {do_}"));
            }
            if !dont.is_empty() {
                text.push_str(&format!("{}don't {dont}", if do_.is_empty() { "" } else { "; " }));
            }
            if !why.is_empty() {
                text.push_str(&format!(" (because {why})"));
            }
            Some((app_stem(&s("app")), text))
        })
        .collect()
}

/// Reflects on the episodes that need it (one short model call each, at most `max`), only while no task runs.
/// Returns the number of lessons added.
pub fn reflect_pending(client: &crate::llm::Client, max: usize) -> usize {
    let Some(store) = Store::open() else { return 0 };
    let m = store.load();
    let mut added = 0;
    for i in worth_reflecting(&m).into_iter().rev().take(max) {
        if BUSY.load(Ordering::SeqCst) {
            break;
        }
        let e = &m.episodes[i];
        let input = format!(
            "Request words: {}\nApp: {}\nOutcome: {} in {} steps, {:.0} s\nSignals: {}\nSteps:\n{}",
            e.when.join(" "),
            e.app,
            if e.success { "success" } else { "failed" },
            e.steps,
            e.seconds,
            e.signals.join("; "),
            e.trajectory.join("\n")
        );
        let messages = [json!({ "role": "system", "content": REFLECT }), json!({ "role": "user", "content": input })];
        let stop = AtomicBool::new(false);
        let reply = client.stream(&messages, &json!([]), crate::llm::Opts { effort: Some("low"), ..Default::default() }, &stop, &mut |_| {});
        if BUSY.load(Ordering::SeqCst) {
            break;
        }
        let lessons = reply.ok().and_then(|r| r.text).map(|t| parse_reflection(&t)).unwrap_or_default();
        let (when, app, at) = (e.when.clone(), e.app.clone(), e.at);
        let _ = store.update(|m| {
            for (lapp, text) in &lessons {
                let lapp = if lapp.is_empty() { app.clone() } else { lapp.clone() };
                m.add(Kind::Insight, &lapp, &when, text, "reflection", now_ms());
                added += 1;
            }
            if let Some(ep) = m.episodes.iter_mut().find(|x| x.at == at) {
                ep.reflected = true;
            }
        });
    }
    added
}

/// Runs [`reflect_pending`] on a background thread after a short quiet time, unless a task starts meanwhile.
pub fn reflect_when_idle(client: std::sync::Arc<crate::llm::Client>) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(5));
        if !BUSY.load(Ordering::SeqCst) {
            reflect_pending(&client, 2);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, name: &str) -> Element {
        Element { role: role.into(), name: name.into(), runtime_id: "1.2".into(), ..Default::default() }
    }

    fn trace(goal: &str, acts: &[(&str, &str, bool, &str)]) -> Trace {
        Trace {
            goal_words: procedure_words(goal),
            acts: acts
                .iter()
                .map(|(tool, target, ok, effect)| Act { tool: tool.to_string(), target: target.to_string(), app: "notepad".into(), ok: *ok, effect: effect.to_string() })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn personal_data_is_never_stored() {
        assert_eq!(clean("type \"Dear John, my card is 4111\" into the body", 200), "type <text> into the body");
        assert_eq!(clean("mail jane.doe@example.com at https://x.com/u/123?k=9", 200), "mail <address> at x.com");
        assert_eq!(clean("call 0612345678 now", 200), "call <number> now");
        // Request words are kept only when the knowledge base knows them: names and private words go.
        let words = procedure_words("send Kowalczyk the Zorblax invoice and turn on bluetooth 0612345678");
        assert!(words.contains(&"bluetooth".to_string()), "{words:?}");
        assert!(!words.iter().any(|w| w.contains("kowalczyk") || w.contains("zorblax") || w.contains("0612")), "{words:?}");
        // Content elements keep only their role; controls keep their label, unless it looks private.
        assert_eq!(control_label(&el("ListItem", "Re: salary review Jane")), "ListItem");
        assert_eq!(control_label(&el("Button", "Save")), "Button \"Save\"");
        assert_eq!(control_label(&el("Button", "jane@example.com")), "Button");
        // A whole failed task: nothing typed or private ends up in the file.
        let mut m = Memory::default();
        let mut t = trace("write to Kowalczyk about the Zorblax invoice in notepad", &[("type_text", "Edit", false, "error: field shows \"Dear Kowalczyk\"")]);
        t.signals.push("x".into());
        learn_from(&mut m, &t, End::Failed, 4, 10.0, 100, 1);
        let all = serde_json::to_string(&m).unwrap().to_lowercase();
        assert!(!all.contains("kowalczyk") && !all.contains("zorblax") && !all.contains("dear"), "{all}");
    }

    #[test]
    fn same_meaning_is_merged_and_counted() {
        let mut m = Memory::default();
        let when = vec!["font".to_string()];
        m.add(Kind::Trick, "notepad", &when, "for Button \"Font\", click did nothing; press_keys worked", "signals", 1);
        m.add(Kind::Trick, "notepad", &when, "for button \"Font\": click did nothing, press_keys worked", "signals", 2);
        m.add(Kind::Trick, "paint", &when, "for Button \"Font\", click did nothing; press_keys worked", "signals", 3);
        assert_eq!(m.lessons.len(), 2, "{:#?}", m.lessons);
        assert_eq!(m.lessons.iter().find(|l| l.app == "notepad").unwrap().count, 2);
    }

    #[test]
    fn unused_lessons_decay_and_caps_hold() {
        let day = 86_400_000u64;
        let mut m = Memory::default();
        m.add(Kind::Warning, "a", &[], "old single lesson", "signals", 0);
        m.add(Kind::Warning, "b", &[], "often seen lesson", "signals", 0);
        m.lessons[1].count = 8;
        m.tidy(80 * day);
        assert_eq!(m.lessons.len(), 1, "a lesson seen once fades after a few half-lives; one seen often stays");
        m.tidy(130 * day);
        assert!(m.lessons.is_empty(), "nothing stays past the maximum age");
        for i in 0..(MAX_LESSONS + 50) {
            m.add(Kind::Trick, "x", &[], &format!("lesson number {} {}", ["alpha", "beta", "gamma"][i % 3], "z".repeat(i % 40 + 1)), "signals", 0);
        }
        m.tidy(0);
        assert!(m.lessons.len() <= MAX_LESSONS);
    }

    #[test]
    fn learns_tricks_warnings_and_that_success_overrides_failure() {
        let mut m = Memory::default();
        let fail = trace("change the font size in notepad", &[("click", "Button \"Font\"", false, "no effect")]);
        learn_from(&mut m, &fail, End::Failed, 9, 30.0, 1000, 1);
        assert_eq!(m.lessons.len(), 1);
        assert_eq!(m.lessons[0].kind, Kind::Warning);
        assert!(m.for_goal("make the notepad font size bigger").iter().any(|l| l.kind == Kind::Warning));
        let ok = trace(
            "change the font size in notepad",
            &[("click", "Button \"Font\"", false, "no effect"), ("press_keys", "Button \"Font\"", true, "verified")],
        );
        learn_from(&mut m, &ok, End::Success, 5, 12.0, 800, 2);
        assert!(!m.lessons.iter().any(|l| l.kind == Kind::Warning), "the success replaced the warning");
        let trick = m.lessons.iter().find(|l| l.kind == Kind::Trick).expect("a trick");
        assert!(trick.text.contains("press_keys worked"), "{}", trick.text);
        assert_eq!(m.for_app("NOTEPAD.EXE", "anything").len(), 1);
    }

    #[test]
    fn corrections_and_repeats_are_signals_and_preferences_are_learned() {
        assert!(is_correction("no, the other one"));
        assert!(is_correction("Non, avec Firefox"));
        assert!(!is_correction("open notepad"));
        assert_eq!(named_app("non, avec Firefox").map(|p| p.1), Some("Firefox".into()));
        let mut m = Memory::default();
        let t = Trace { preference: named_app("no, use firefox"), ..Default::default() };
        learn_from(&mut m, &t, End::Success, 2, 3.0, 10, 1);
        assert!(m.for_goal("search the web for news").iter().any(|l| l.text.contains("Firefox")));
    }

    #[test]
    fn element_routes_persist_per_app() {
        let mut m = Memory::default();
        let e = el("Button", "Apply");
        m.note_route("myapp", &element_key(&e), 1);
        assert!(m.needs_mouse("C:\\x\\MyApp.exe", &e));
        assert!(!m.needs_mouse("other.exe", &e));
        assert!(!m.needs_mouse("myapp.exe", &el("Button", "Cancel")));
    }

    #[test]
    fn reflection_replies_become_lessons_and_only_worthy_tasks_are_reflected() {
        let l = parse_reflection(r#"Sure: {"lessons":[{"app":"SystemSettings.exe","when":"default browser","do":"open ms-settings:defaultapps and search the browser","dont":"scroll the whole list","why":"the list is long"}]}"#);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].0, "systemsettings");
        assert!(l[0].1.contains("ms-settings:defaultapps") && l[0].1.contains("don't scroll"));
        assert!(parse_reflection("no json").is_empty());
        let ep = |steps: usize, success: bool, signals: Vec<String>| Episode {
            when: vec!["font".into()],
            app: "notepad".into(),
            success,
            steps,
            seconds: 1.0,
            tokens: 1,
            signals,
            trajectory: vec!["click".into()],
            at: steps as u64,
            reflected: false,
        };
        let m = Memory { episodes: vec![ep(4, true, vec![]), ep(5, true, vec![]), ep(14, true, vec![]), ep(3, false, vec![]), ep(2, false, vec!["the user stopped Foxy or took over".into()])], ..Default::default() };
        assert_eq!(worth_reflecting(&m), vec![2, 3], "the long run and the real failure, not the user's stop");
    }

    #[test]
    fn store_round_trips_and_forgets() {
        let path = std::env::temp_dir().join(format!("foxy-exp-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let s = Store::at(&path);
        s.update(|m| m.add(Kind::Trick, "notepad", &[], "use the gear Settings for the font", "signals", now_ms())).unwrap();
        assert!(s.load().export().contains("gear Settings"));
        assert!(s.forget(Some(1)).unwrap());
        assert!(s.load().lessons.is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
