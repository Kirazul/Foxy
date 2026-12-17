//! The normal Foxy app: tray, hotkey, popup, voice, mascot, Settings, and one agent worker.
//!
//! Threads: Foxy's face runs its own UI thread; this main thread routes events; one worker thread owns the
//! screen reader and runs tasks one at a time; voice, model probes and saving run on short-lived threads.
//!
//! The model settings are read when they are used (each task, each transcription), so what the user saves in
//! Settings applies to the next request without a restart.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use foxy_brain::{Client, Host};
use foxy_core::{Pose, Rect};
use foxy_face::{Face, FaceCmd, FaceEvent, ModelList, Settings};
use foxy_guard::Takeover;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

use crate::{config, models};

/// State shared between the event router and the agent's host.
#[derive(Default)]
struct Shared {
    approvals: Mutex<HashMap<u64, Sender<bool>>>,
    question: Mutex<Option<Sender<String>>>,
    busy: AtomicBool,
    next_id: AtomicU64,
    memory: Mutex<Memory>,
}

/// What the agent sees of the app: Foxy's face plus approvals and questions routed through the router.
struct AppHost {
    face: Face,
    shared: Arc<Shared>,
    takeover: Takeover,
    /// Foxy's cursor overlay is up for this task (from his first action until the task ends).
    overlay: AtomicBool,
}

/// How many earlier turns Foxy keeps in mind, and how long a quiet pause ends the conversation.
const MEMORY_TURNS: usize = 8;
const MEMORY_IDLE: Duration = Duration::from_secs(30 * 60);

/// The running conversation: earlier requests and Foxy's answers, newest last.
#[derive(Default)]
struct Memory {
    turns: VecDeque<(String, String)>,
    last: Option<Instant>,
}

impl Memory {
    fn recall(&mut self) -> Vec<(String, String)> {
        if self.last.is_some_and(|t| t.elapsed() > MEMORY_IDLE) {
            self.turns.clear();
        }
        self.turns.iter().cloned().collect()
    }

    fn remember(&mut self, asked: &str, answered: &str) {
        if self.turns.len() == MEMORY_TURNS {
            self.turns.pop_front();
        }
        self.turns.push_back((asked.to_string(), answered.to_string()));
        self.last = Some(Instant::now());
    }
}

impl Host for AppHost {
    fn user_name(&self) -> Option<String> {
        crate::config::user_name()
    }

    fn earlier(&self) -> Vec<(String, String)> {
        self.shared.memory.lock().unwrap().recall()
    }

    fn say(&self, text: &str) {
        self.face.send(FaceCmd::Say(text.to_string()));
        self.face.send(FaceCmd::Log(format!("· {text}")));
    }
    fn pose(&self, pose: Pose) {
        self.face.send(FaceCmd::Pose(pose));
    }
    fn target(&self, rect: Rect) {
        self.face.send(FaceCmd::Target(rect));
    }
    fn approve(&self, action: &str, reason: &str) -> bool {
        self.users_turn(|| self.approve_now(action, reason))
    }
    fn ask(&self, question: &str) -> Option<String> {
        self.users_turn(|| self.ask_now(question))
    }
    fn driving(&self, on: bool) {
        // The take-over watch runs for the whole task (see agent_worker), also while Foxy thinks between steps:
        // otherwise the user could grab the mouse while he thinks and he would pull it back mid-motion. Only
        // approvals and questions, where it's the user's turn, pause it (`users_turn`).
        if on {
            self.takeover.arm(true);
            // The cursor overlay only once Foxy acts: never for chat or look-only answers.
            if !self.overlay.swap(true, Ordering::SeqCst) {
                self.face.send(FaceCmd::CursorSkin(true));
            }
        }
    }
}

impl AppHost {
    /// The user's turn in the middle of a task (an approval or a question): no take-over watch while they answer
    /// (Esc on the card means Deny, not Stop). Without the shared cursor Foxy's halo also leaves the user's
    /// pointer meanwhile; with it, Foxy's own pointer just waits where it is.
    fn users_turn<T>(&self, f: impl FnOnce() -> T) -> T {
        let legacy = !self.takeover.is_shared() && self.overlay.load(Ordering::SeqCst);
        self.takeover.arm(false);
        if legacy {
            self.face.send(FaceCmd::CursorSkin(false));
        }
        let out = f();
        if legacy {
            self.face.send(FaceCmd::CursorSkin(true));
        }
        self.takeover.arm(true);
        out
    }

    fn approve_now(&self, action: &str, reason: &str) -> bool {
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.shared.approvals.lock().unwrap().insert(id, tx);
        let mut text = format!("Allow: {action}?");
        if !reason.is_empty() {
            text.push_str(&format!("\n{reason}"));
        }
        self.face.send(FaceCmd::Say(format!("May I {action}?")));
        self.face.send(FaceCmd::Approve { id, text });
        let answer = rx.recv_timeout(Duration::from_secs(300));
        if answer.is_err() {
            // Timed out: take the card away so it can't be answered later or hide the next one.
            self.face.send(FaceCmd::CancelApproval(id));
        }
        let ok = answer.unwrap_or(false);
        self.shared.approvals.lock().unwrap().remove(&id);
        self.face.send(FaceCmd::Log(format!("{} {action}", if ok { "✓ allowed:" } else { "✗ denied:" })));
        ok
    }
    fn ask_now(&self, question: &str) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        *self.shared.question.lock().unwrap() = Some(tx);
        self.face.send(FaceCmd::Say(question.to_string()));
        self.face.send(FaceCmd::Log(format!("? {question}")));
        self.face.send(FaceCmd::ShowPopup);
        let answer = rx.recv_timeout(Duration::from_secs(300)).ok();
        *self.shared.question.lock().unwrap() = None;
        if answer.is_none() {
            self.face.send(FaceCmd::HidePopup);
        }
        answer
    }
}

fn message(text: &str) {
    // SAFETY: plain modal message box with valid strings.
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("Foxy"), MB_OK | MB_ICONINFORMATION);
    }
}

/// Run Foxy until the user quits. Returns the process exit code.
pub fn run() -> Result<i32> {
    // One Foxy per user session.
    // SAFETY: creating a named mutex; the handle lives for the whole process.
    let _instance = unsafe { CreateMutexW(None, true, w!("Local\\FoxyAgent-1")) };
    // SAFETY: reads the last error of the call above on this thread.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        message("Foxy is already running.\n\nUse his hotkey (shown in the tray icon's tooltip) or click the tray fox.");
        return Ok(0);
    }

    let (events_tx, events_rx) = mpsc::channel::<FaceEvent>();
    let face = Face::start(events_tx.clone())?;
    let takeover = Takeover::start();
    let shared = Arc::new(Shared::default());
    let (tasks_tx, tasks_rx) = mpsc::channel::<String>();

    let host = AppHost { face: face.clone(), shared: shared.clone(), takeover: takeover.clone(), overlay: AtomicBool::new(false) };
    std::thread::Builder::new().name("foxy-agent".into()).spawn(move || agent_worker(host, tasks_rx))?;

    greet(&face, &shared);
    route_events(&face, &shared, &takeover, &tasks_tx, &events_tx, events_rx);
    face.join();
    Ok(0)
}

/// "Tap Ctrl+Alt+F for the quick bar, …", or how to reach Foxy without a hotkey.
fn gestures(hotkey: &str) -> String {
    if hotkey.is_empty() {
        "Click my tray icon to chat.".to_string()
    } else {
        format!("Tap {hotkey} for the quick bar, double-tap for the full chat, or hold it to talk.")
    }
}

/// First words: the welcome window on first run; else hello by name, or Settings when no model is set up.
fn greet(face: &Face, shared: &Arc<Shared>) {
    let hotkey = face.hotkey();
    let Some(name) = config::user_name() else {
        face.send(FaceCmd::ShowWelcome(config::current(hotkey)));
        return;
    };
    if config::model().is_none() {
        need_model(face, shared, &format!("Hi {name}! "));
        return;
    }
    announce(face, shared, Pose::Peek, &format!("Hi {name}! {}", gestures(&hotkey)));
}

/// Foxy pops in, says `text`, and leaves after reading time (unless a task started meanwhile).
fn announce(face: &Face, shared: &Arc<Shared>, pose: Pose, text: &str) {
    face.send(FaceCmd::Enter { target: None });
    face.send(FaceCmd::Pose(pose));
    face.send(FaceCmd::Say(text.to_string()));
    let (face, shared, wait) = (face.clone(), shared.clone(), reading_time(text));
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        if !shared.busy.load(Ordering::SeqCst) {
            face.send(FaceCmd::Leave);
        }
    });
}

/// No model key: say so and open Settings.
fn need_model(face: &Face, shared: &Arc<Shared>, prefix: &str) {
    face.send(FaceCmd::Log("✗ No model yet: add an API key in Settings.".into()));
    announce(face, shared, Pose::Ask, &format!("{prefix}I need a model to think with — opening Settings."));
    face.send(FaceCmd::ShowSettings(config::current(face.hotkey())));
}

fn open_settings(face: &Face) {
    face.send(FaceCmd::ShowSettings(config::current(face.hotkey())));
}

/// Store what the Settings (or welcome) window sent and apply what can change live. Returns false on failure.
fn apply_settings(face: &Face, s: &Settings) -> bool {
    match config::save(&config::changes(s)) {
        Ok(()) => {
            foxy_face::set_fox_size(s.fox_size);
            if config::model().is_some_and(|c| !c.stt_is_local()) {
                foxy_voice::local::unload(); // voice moved to the cloud: free the offline model now
            }
            face.send(FaceCmd::Restyle);
            if !s.hotkey.is_empty() && s.hotkey != face.hotkey() {
                face.send(FaceCmd::SetHotkey(s.hotkey.clone()));
            }
            true
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ Couldn't save the settings: {e}")));
            false
        }
    }
}

/// "Settings saved" in the chat and in Foxy's bubble.
fn settings_saved(face: &Face, shared: &Arc<Shared>) {
    face.send(FaceCmd::Log("✓ Settings saved".into()));
    let text = match config::model() {
        Some(cfg) => format!("Settings saved. I'll think with {} from your next request.", cfg.model),
        None => "Settings saved, but I still need an API key to think with.".to_string(),
    };
    announce(face, shared, Pose::Happy, &text);
}

/// List the models at the endpoints in `s` (typed values over saved ones) and send both lists to the face.
fn probe_models(face: &Face, id: u32, s: &Settings) {
    let send = |stt: bool, models: Result<Vec<String>, String>, ms: u64| face.send(FaceCmd::Models(ModelList { id, stt, models, ms }));
    let Some(cfg) = config::model_with(&config::changes(s)) else {
        send(false, Err("Add an API key first".into()), 0);
        send(true, Err("Add an API key first".into()), 0);
        return;
    };
    let chat = models::list(&cfg.base_url, &cfg.api_key);
    let ms = |r: &Result<(Vec<String>, u64), String>| r.as_ref().map_or(0, |r| r.1);
    send(false, chat.clone().map(|(ids, _)| models::chat_models(&ids, models::kind(&cfg.base_url))), ms(&chat));
    if cfg.stt_is_local() {
        send(true, Ok(vec![foxy_voice::local::MODEL_NAME.to_string()]), 0);
        return;
    }
    let same = cfg.stt_base_url.trim_end_matches('/').eq_ignore_ascii_case(cfg.base_url.trim_end_matches('/')) && cfg.stt_api_key == cfg.api_key;
    let stt = if same { chat } else { models::list(&cfg.stt_base_url, &cfg.stt_api_key) };
    let stt_ms = ms(&stt);
    let stt = match stt {
        Ok(_) if models::kind(&cfg.stt_base_url) == models::Kind::Claude => {
            Err("The Claude API has no speech-to-text: pick Local (offline), Groq or OpenAI".to_string())
        }
        other => other.map(|(ids, _)| models::speech_models(&ids)),
    };
    send(true, stt, stt_ms);
}

/// The main thread's job: turn UI events into actions.
fn route_events(
    face: &Face,
    shared: &Arc<Shared>,
    takeover: &Takeover,
    tasks: &Sender<String>,
    events_tx: &Sender<FaceEvent>,
    events: Receiver<FaceEvent>,
) {
    let mut recorder: Option<foxy_voice::Recorder> = None;
    for ev in events {
        match ev {
            FaceEvent::Submit(text) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                if text.eq_ignore_ascii_case("/settings") {
                    open_settings(face);
                } else if text.eq_ignore_ascii_case("/new") && !shared.busy.load(Ordering::SeqCst) {
                    shared.memory.lock().unwrap().turns.clear();
                    face.send(FaceCmd::Log("· New conversation: earlier requests are forgotten".into()));
                } else if let Some(answer) = shared.question.lock().unwrap().take() {
                    face.send(FaceCmd::Log(format!("you: {text}")));
                    let _ = answer.send(text);
                } else if shared.busy.load(Ordering::SeqCst) {
                    face.send(FaceCmd::Say("I'm still on the last task. Press Stop first.".into()));
                } else if config::model().is_none() {
                    need_model(face, shared, "");
                } else {
                    face.send(FaceCmd::Log(format!("you: {text}")));
                    let _ = tasks.send(text);
                }
            }
            FaceEvent::Approval { id, allow } => {
                if let Some(tx) = shared.approvals.lock().unwrap().remove(&id) {
                    let _ = tx.send(allow);
                }
            }
            FaceEvent::StopRequested => {
                takeover.cancel();
                for (id, tx) in shared.approvals.lock().unwrap().drain() {
                    face.send(FaceCmd::CancelApproval(id));
                    let _ = tx.send(false);
                }
                shared.question.lock().unwrap().take();
            }
            FaceEvent::HoldStart => match foxy_voice::Recorder::start() {
                Ok(r) => {
                    recorder = Some(r);
                    face.send(FaceCmd::Listening(true));
                    // Load the offline model while the user talks, so the text is ready the moment they let go.
                    if let Some(cfg) = config::model() {
                        foxy_voice::warm_up(&cfg);
                    }
                }
                Err(e) => face.send(FaceCmd::Log(format!("Microphone unavailable: {e}"))),
            },
            FaceEvent::HoldEnd => {
                face.send(FaceCmd::Listening(false));
                if let Some(rec) = recorder.take() {
                    let (face, shared, events_tx) = (face.clone(), shared.clone(), events_tx.clone());
                    std::thread::spawn(move || transcribe_and_submit(rec, &face, &shared, &events_tx));
                }
            }
            FaceEvent::HotkeyTap => {}
            FaceEvent::OpenSettings => open_settings(face),
            FaceEvent::SaveSettings(s) => {
                if apply_settings(face, &s) {
                    settings_saved(face, shared);
                }
            }
            FaceEvent::ProbeModels { id, settings } => {
                let face = face.clone();
                std::thread::spawn(move || probe_models(&face, id, &settings));
            }
            FaceEvent::Welcome { name, settings } => {
                let saved = settings.as_ref().is_some_and(|s| apply_settings(face, s));
                let hello = if name.is_empty() { "Hi!".to_string() } else { format!("Hi {name}!") };
                let text = if saved || config::model().is_some() {
                    format!("{hello} {}", gestures(&face.hotkey()))
                } else {
                    format!("{hello} Add a model key in Settings whenever you're ready.")
                };
                announce(face, shared, Pose::Happy, &text);
            }
            FaceEvent::Quit => {
                takeover.cancel();
                break;
            }
        }
    }
}

/// Voice: stop recording, turn speech into text, show it briefly so a wrong word can be fixed, then send.
fn transcribe_and_submit(rec: foxy_voice::Recorder, face: &Face, shared: &Arc<Shared>, events: &Sender<FaceEvent>) {
    let wav = match rec.stop() {
        Ok(w) => w,
        Err(e) if e.downcast_ref::<foxy_voice::NoSpeech>().is_some() => {
            face.send(FaceCmd::Log("I didn't hear anything.".into()));
            return;
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("Recording failed: {e}")));
            return;
        }
    };
    // The settings as they are now (they may have changed in Settings since startup).
    let Some(cfg) = config::model() else {
        need_model(face, shared, "");
        return;
    };
    if models::kind(&cfg.stt_base_url) == models::Kind::Claude {
        face.send(FaceCmd::Log("✗ The Claude API has no speech-to-text. Pick Local (offline), Groq or OpenAI in Settings → Voice.".into()));
        face.send(FaceCmd::Say("I can't hear with the Claude API. Pick Local (offline) for voice in Settings: it needs no key.".into()));
        return;
    }
    if cfg.stt_is_local() && foxy_voice::local::installed().is_none() && !download_voice(face) {
        return;
    }
    // Foxy's name and the open apps help the speech model spell them right.
    let mut words = vec!["Foxy".to_string(), "Notepad".to_string()];
    for w in foxy_eyes::list_windows().iter().take(8) {
        let name = w.process.trim_end_matches(".exe").to_string();
        if !words.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            words.push(name);
        }
    }
    let hint = format!("Foxy, open an app. {}", words.join(", "));
    match foxy_voice::transcribe(&cfg, &wav, Some(&hint)) {
        Ok(text) if !text.trim().is_empty() => {
            face.send(FaceCmd::SetInput(text.trim().to_string()));
            std::thread::sleep(Duration::from_millis(600));
            face.send(FaceCmd::SetInput(String::new()));
            face.send(FaceCmd::HidePopup);
            let _ = events.send(FaceEvent::Submit(text));
        }
        Ok(_) => face.send(FaceCmd::Log("I didn't catch that.".into())),
        Err(e) => face.send(FaceCmd::Log(format!("Speech-to-text failed: {e}"))),
    }
}

/// A portable Foxy's first take with offline voice: download the engine once, showing progress. False on failure.
fn download_voice(face: &Face) -> bool {
    let mb = foxy_voice::local::download_size() / 1_000_000;
    face.send(FaceCmd::Log(format!("· Getting offline voice ready: a one-time {mb} MB download…")));
    let mut last = 0;
    let result = foxy_voice::local::install(&mut |done, total| {
        let pct = done * 100 / total.max(1);
        if pct >= last + 25 && pct < 100 {
            last = pct - pct % 25;
            face.send(FaceCmd::Log(format!("· Offline voice: {last}%")));
        }
    });
    match result {
        Ok(_) => {
            face.send(FaceCmd::Log("✓ Offline voice is ready. It works without internet from now on.".into()));
            true
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ Couldn't get offline voice: {e:#}. Hold the hotkey to try again, or pick a cloud voice in Settings.")));
            false
        }
    }
}

/// Owns the screen reader and runs tasks one by one, each with the model settings of that moment.
fn agent_worker(host: AppHost, tasks: Receiver<String>) {
    let mut eyes = match foxy_eyes::Eyes::new() {
        Ok(e) => e,
        Err(e) => {
            host.face.send(FaceCmd::Log(format!("Foxy can't read the screen: {e}")));
            return;
        }
    };
    for goal in tasks {
        let face = &host.face;
        // Built per task (cheap), so a model saved in Settings applies to the next request.
        let Some(cfg) = config::model() else {
            need_model(face, &host.shared, "");
            continue;
        };
        let client = Client::new(cfg);
        host.shared.busy.store(true, Ordering::SeqCst);
        face.send(FaceCmd::Busy(true));
        face.send(FaceCmd::Enter { target: foxy_eyes::target_window().map(|w| w.rect) });
        let mut out = foxy_brain::run_task(&goal, &client, &mut eyes, &host, &host.takeover);
        host.takeover.arm(false);
        if host.takeover.taken_over() && !out.success {
            out.summary = format!("{} Say \"continue\" when you want me to pick it up again.", out.summary.trim_end());
        }
        host.shared.memory.lock().unwrap().remember(&goal, &out.summary);
        // Foxy's cursor overlay (shown by his first action, see `driving`) goes when the task ends.
        if host.overlay.swap(false, Ordering::SeqCst) {
            face.send(FaceCmd::CursorSkin(false));
        }
        face.send(FaceCmd::Pose(if out.success { Pose::Happy } else { Pose::Puzzled }));
        face.send(FaceCmd::Say(out.summary.clone()));
        face.send(FaceCmd::Log(format!("{} {}", if out.success { "✓" } else { "✗" }, out.summary)));
        let plural = if out.steps == 1 { "" } else { "s" };
        face.send(FaceCmd::Log(format!("· {} step{plural} · {:.1} s", out.steps, out.seconds)));
        // Foxy answers in his own bubble (the chat stays closed unless the user opened it) and stays long enough
        // to read the answer.
        std::thread::sleep(reading_time(&out.summary));
        face.send(FaceCmd::Leave);
        face.send(FaceCmd::Busy(false));
        host.shared.busy.store(false, Ordering::SeqCst);
    }
}

/// How long Foxy keeps an answer on screen: enough to read it, 3 to 14 seconds.
fn reading_time(text: &str) -> Duration {
    let chars = text.chars().count() as u64;
    Duration::from_millis((2500 + 45 * chars).clamp(3000, 14000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gestures_name_all_three() {
        let g = gestures("Ctrl+Alt+F");
        assert!(g.contains("Tap Ctrl+Alt+F") && g.contains("double-tap") && g.contains("hold"));
        assert!(gestures("").contains("tray"));
    }

    #[test]
    fn memory_keeps_the_last_turns_and_forgets_after_a_pause() {
        let mut m = Memory::default();
        for i in 0..10 {
            m.remember(&format!("q{i}"), "a");
        }
        let turns = m.recall();
        assert_eq!(turns.len(), MEMORY_TURNS);
        assert_eq!(turns[0].0, "q2");
        m.last = Some(Instant::now() - MEMORY_IDLE - Duration::from_secs(1));
        assert!(m.recall().is_empty());
    }

    #[test]
    fn reading_time_is_bounded() {
        assert_eq!(reading_time(""), Duration::from_millis(3000));
        assert_eq!(reading_time(&"x".repeat(1000)), Duration::from_millis(14000));
    }
}
