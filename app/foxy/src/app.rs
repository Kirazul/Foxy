//! The normal Foxy app: tray, hotkey, popup, voice, mascot, Settings, and one agent worker.
//!
//! Threads: Foxy's face runs its own UI thread; this main thread routes events; one worker thread owns the
//! screen reader and runs tasks one at a time; voice (a level watcher per take, then the transcription), model
//! probes and saving run on short-lived threads; the wake word listener owns its own microphone stream while it
//! is on. Voice is always offline (`foxy_voice::local`).
//!
//! Talking to Foxy while a task runs (the hotkeys, the mic button, "Foxy", or just starting to speak when the
//! wake word is on) holds the task's next action; what the user says, or types, is classified
//! ([`foxy_brain::interrupt`]) and stops, pauses, resumes, steers, queues behind, or replaces the task, or is
//! answered on the side (see `interrupts`).
//!
//! Voice never opens the chat. With the chat closed, Foxy listens from the screen edge (his bubble shows
//! "Listening…"), the words are sent as soon as the user stops talking, and he answers in his bubble. With the
//! chat open, the take shows there and the words land in its input first.
//!
//! The model settings are read when they are used (each task, each transcription), so what the user saves in
//! Settings applies to the next request without a restart.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Result;
use foxy_brain::{Client, Host};
use foxy_core::i18n::{Msg, t, tf};
use foxy_core::{Pose, Rect};
use foxy_face::sound::{self, Cue};
use foxy_face::{Face, FaceCmd, FaceEvent, Mic, Mode, ModelList, OllamaInfo, Settings, VoiceEngine, VoiceModelInfo};
use foxy_guard::Takeover;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;

use crate::{config, models, relaunch};

pub(crate) mod interrupts;
use foxy_brain::interrupt::control::{Control, Gate, HoldBy, Source};
use interrupts::{apply, interject, send_view};

/// State shared between the event router and the agent's host.
#[derive(Default)]
struct Shared {
    approvals: Mutex<HashMap<u64, Sender<bool>>>,
    question: Mutex<Option<Sender<String>>>,
    busy: AtomicBool,
    /// A task is running (not just showing its answer).
    running: AtomicBool,
    /// Holds, pauses, what the user said to the task, the queue (see `interrupts`).
    control: Control,
    /// Where the take being transcribed came from (a "yes" by voice counts only from a deliberate take).
    take_source: Mutex<Option<Source>>,
    /// The running task's progress: its latest phase and the lines Foxy said (for side questions).
    progress: Mutex<interrupts::Progress>,
    /// Starts a task (queued, replacing, resumed) from any thread.
    tasks: std::sync::OnceLock<Sender<(String, bool)>>,
    /// The take-over watch, for the effects of what the user says.
    takeover: std::sync::OnceLock<Takeover>,
    /// A spoken reply was turned down when the user started talking, at this moment (it resumes without words).
    ducked: Mutex<Option<Instant>>,
    /// The text of a take transcribed early, during the pause that ended it (see `watch_take`).
    early: Mutex<Option<String>>,
    /// A voice take is recording.
    taking: AtomicBool,
    /// A voice take is being turned into text (one at a time).
    transcribing: AtomicBool,
    /// The wake word listener, while it is on.
    wake: Mutex<Option<foxy_voice::wake::Listener>>,
    /// The listener is being started (it may first download its model).
    wake_starting: AtomicBool,
    /// What the listener heard just before asking for a take (the audio, and whether plain speech rather than
    /// "Foxy" started it), for that take.
    heard: Mutex<Option<(Vec<i16>, bool)>>,
    /// When the user stopped talking in the take being transcribed, to measure how fast the words go out.
    speech_end: Mutex<Option<Instant>>,
    /// Takes started by plain speech during this task that heard nothing; after [`FALSE_STARTS`], speech no
    /// longer pauses it (music or a TV, not the user).
    false_starts: AtomicU8,
    next_id: AtomicU64,
    memory: Mutex<Memory>,
    /// The next request comes from a voice take (its end gets a sound even when Foxy only talks).
    from_voice: AtomicBool,
    /// The wake phrase and sensitivity the running listener was started with.
    wake_for: Mutex<(String, u8)>,
    /// A speech model download: (model id, percent), and the last error per model.
    model_job: Mutex<Option<(String, u8)>>,
    model_error: Mutex<Option<(String, String)>>,
    model_cancel: AtomicBool,
    /// Ollama's models and a pull in progress, as Settings shows them.
    ollama: Mutex<Option<OllamaInfo>>,
    /// The no-key demo is playing.
    demo: AtomicBool,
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
        self.shared.memory.lock().unwrap_or_else(PoisonError::into_inner).recall()
    }

    fn paused(&self) -> bool {
        self.shared.control.gate() != Gate::Go || self.takeover.yielded()
    }

    fn pause_why(&self) -> foxy_core::UserWait {
        use foxy_core::{ControlPhase, UserWait};
        if self.takeover.yielded() {
            return UserWait::TookOver;
        }
        match self.shared.control.view().phase {
            ControlPhase::TookOver => UserWait::TookOver,
            ControlPhase::Paused => UserWait::Paused,
            _ => UserWait::Talking,
        }
    }

    fn interjection(&self) -> Option<String> {
        self.shared.control.take_steer()
    }

    fn steer_pending(&self) -> bool {
        self.shared.control.steer_pending()
    }

    fn say(&self, text: &str) {
        self.shared.progress.lock().unwrap_or_else(PoisonError::into_inner).said(text);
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
    fn status(&self, status: &foxy_core::TaskStatus) {
        use foxy_core::TaskStatus;
        // The chat's state fox follows every phase.
        self.face.send(FaceCmd::TaskStatus(status.clone()));
        self.shared.progress.lock().unwrap_or_else(PoisonError::into_inner).status(status);
        // The bubble already follows the task (say); it only needs the waits the user should know about.
        match status {
            TaskStatus::Stalled { .. } | TaskStatus::Retrying { .. } => {
                let line = status.line();
                self.face.send(FaceCmd::Say(line.clone()));
                self.face.send(FaceCmd::Log(format!("· {line}")));
            }
            TaskStatus::WaitingForYou { .. } => self.face.send(FaceCmd::Log(format!("· {}", status.line()))),
            _ => {}
        }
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
        self.shared.approvals.lock().unwrap_or_else(PoisonError::into_inner).insert(id, tx);
        let mut text = tf(Msg::AllowAction, &[("action", &action)]);
        if !reason.is_empty() {
            text.push_str(&format!("\n{reason}"));
        }
        self.face.send(FaceCmd::Say(tf(Msg::MayI, &[("action", &action)])));
        self.face.send(FaceCmd::Approve { id, text });
        sound::play(Cue::Ask);
        // The card is the main way to answer; a yes or no in the chat or by voice counts too (see
        // `interrupts`: a spoken yes only from a take the user started on purpose after the card showed).
        self.shared.control.with(|s| s.set_awaiting(foxy_brain::interrupt::Awaiting::Approval, Instant::now()));
        send_view(&self.face, &self.shared);
        let started = Instant::now();
        let mut reminded = false;
        let answer = loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(a) => break Ok(a),
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if self.takeover.taken_over() {
                break Err(());
            }
            if !reminded && started.elapsed() > APPROVAL_REMIND {
                reminded = true;
                self.face.send(FaceCmd::Say(format!("{} {}", tf(Msg::MayI, &[("action", &action)]), t(Msg::StatusYourOk))));
            }
            if started.elapsed() > APPROVAL_WAIT {
                break Err(());
            }
        };
        self.shared.control.with(|s| {
            if s.awaiting() == foxy_brain::interrupt::Awaiting::Approval {
                s.set_awaiting(foxy_brain::interrupt::Awaiting::Nothing, Instant::now());
            }
        });
        if answer.is_err() {
            // Timed out: take the card away so it can't be answered later or hide the next one.
            self.face.send(FaceCmd::CancelApproval(id));
        }
        let ok = answer.unwrap_or(false);
        self.shared.approvals.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        let line = if ok { format!("✓ {}", tf(Msg::Allowed, &[("action", &action)])) } else { format!("✗ {}", tf(Msg::Denied, &[("action", &action)])) };
        self.face.send(FaceCmd::Log(line));
        ok
    }
    fn ask_now(&self, question: &str) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        *self.shared.question.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        self.shared.control.with(|s| s.set_awaiting(foxy_brain::interrupt::Awaiting::Question, Instant::now()));
        self.face.send(FaceCmd::Log(format!("? {question}")));
        // Never pulled in front of the user's work: with the chat open the question is in it; closed, the bubble
        // asks (a click on it opens the chat to answer), with the "ask" sound either way.
        if !foxy_face::chat_open() {
            self.face.send(FaceCmd::SayReachable(question.to_string()));
        }
        sound::play(Cue::Ask);
        let answer = rx.recv_timeout(APPROVAL_WAIT).ok();
        *self.shared.question.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.shared.control.with(|s| {
            if s.awaiting() == foxy_brain::interrupt::Awaiting::Question {
                s.set_awaiting(foxy_brain::interrupt::Awaiting::Nothing, Instant::now());
            }
        });
        // No answer: the chat stays as it is (the user may have opened it to do something else).
        answer
    }
}

/// An approval or a question waits this long for the user, at most.
const APPROVAL_WAIT: Duration = Duration::from_secs(180);
/// The bubble repeats an unanswered approval after this long.
const APPROVAL_REMIND: Duration = Duration::from_secs(15);

fn message(text: &str) {
    foxy_face::notice(text);
}

/// Run Foxy until the user quits. Returns the process exit code.
pub fn run() -> Result<i32> {
    // The interface language, before anything is shown.
    config::apply_language();
    // One Foxy per user session.
    // SAFETY: creating a named mutex; the handle lives for the whole process.
    let _instance = unsafe { CreateMutexW(None, true, &relaunch::object_name("FoxyAgent-1")) };
    // SAFETY: reads the last error of the call above on this thread.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Foxy is already running: wake that one up (he peeks out and says how to reach him) and leave quietly.
        // A running Foxy too old to listen for this gets the old message box.
        if !relaunch::signal() {
            message(t(Msg::AlreadyRunning));
        }
        return Ok(0);
    }
    // Opened before anything is shown, so a second launch from now on reaches this one.
    let relaunched = relaunch::listen();

    // Keys saved in plain text by older versions move to Windows Credential Manager.
    if relaunch::instance().is_none() {
        config::migrate_keys();
    }
    apply_mode(config::mode());
    let (events_tx, events_rx) = mpsc::channel::<FaceEvent>();
    let face = Face::start(events_tx.clone())?;
    face.send(FaceCmd::Mode(config::mode()));
    let takeover = Takeover::start();
    // A click while Foxy works next to the user pauses him and hands the PC back (Esc and Stop still stop).
    takeover.yield_clicks(true);
    let shared = Arc::new(Shared::default());
    let (tasks_tx, tasks_rx) = mpsc::channel::<(String, bool)>();
    let _ = shared.tasks.set(tasks_tx.clone());
    let _ = shared.takeover.set(takeover.clone());
    interrupts::start_ticker(&face, &shared);

    let host = AppHost { face: face.clone(), shared: shared.clone(), takeover: takeover.clone(), overlay: AtomicBool::new(false) };
    std::thread::Builder::new().name("foxy-agent".into()).spawn(move || agent_worker(host, tasks_rx))?;
    // Which apps the user spends time in (names and minutes only), for "my browser" and the first-turn profile.
    foxy_brain::environment::start_usage_tracking();
    face.send(FaceCmd::VoiceEngine(voice_engine()));

    greet(&face, &shared);
    if let Some(ev) = relaunched {
        let (face, shared) = (face.clone(), shared.clone());
        std::thread::Builder::new().name("foxy-relaunch".into()).spawn(move || {
            while ev.wait() {
                say_here(&face, &shared);
            }
        })?;
    }
    set_wake_word(&face, &shared, &events_tx, config::wake_word());
    route_events(&face, &shared, &takeover, &tasks_tx, &events_tx, events_rx);
    face.join();
    Ok(0)
}

/// "Tap Ctrl+Alt+F for the quick bar, …" and the voice shortcut, or how to reach Foxy without a hotkey.
fn gestures(hotkey: &str, voice: &str) -> String {
    let mut g = if hotkey.is_empty() { t(Msg::GesturesNoKey).to_string() } else { tf(Msg::Gestures, &[("key", &hotkey)]) };
    if !voice.is_empty() {
        g.push(' ');
        g.push_str(&tf(Msg::GesturesVoice, &[("key", &voice)]));
    }
    g
}

/// [`gestures`] for the shortcuts registered now.
fn face_gestures(face: &Face) -> String {
    gestures(&face.hotkey(), &face.voice_hotkey())
}

/// First words: the welcome window on first run; else hello by name, or Settings when no model is set up.
fn greet(face: &Face, shared: &Arc<Shared>) {
    let Some(name) = config::user_name() else {
        face.send(FaceCmd::ShowWelcome(config::current(face)));
        return;
    };
    if config::model().is_none() {
        need_model(face, shared, &format!("{} ", tf(Msg::HiName, &[("name", &name)])));
        return;
    }
    announce(face, shared, Pose::Peek, &format!("{} {}", tf(Msg::HiName, &[("name", &name)]), face_gestures(face)));
}

/// Foxy pops in, says `text`, and leaves after reading time (unless a task started meanwhile).
fn announce(face: &Face, shared: &Arc<Shared>, pose: Pose, text: &str) {
    face.send(FaceCmd::Enter { target: None });
    face.send(FaceCmd::Pose(pose));
    face.send(FaceCmd::Say(text.to_string()));
    leave_after(face, shared, reading_time(text));
}

/// Each announcement's leave timer: only the newest one sends Foxy away (an older one ending while a newer
/// bubble shows would take him away mid-sentence).
static ANNOUNCED: AtomicU64 = AtomicU64::new(0);

fn leave_after(face: &Face, shared: &Arc<Shared>, wait: Duration) {
    let me = ANNOUNCED.fetch_add(1, Ordering::SeqCst) + 1;
    let (face, shared) = (face.clone(), shared.clone());
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        if ANNOUNCED.load(Ordering::SeqCst) == me && !shared.busy.load(Ordering::SeqCst) {
            face.send(FaceCmd::Leave);
        }
    });
}

/// How long the "I'm already here" bubble keeps Foxy on screen (clicking him or it opens the chat meanwhile).
const HERE_FOR: Duration = Duration::from_secs(20);

/// Foxy was launched again while running: he peeks out and says how to reach him. He stays while the bubble does.
fn say_here(face: &Face, shared: &Arc<Shared>) {
    let (phrase, _) = wake_setting();
    let text = here_text(&face.hotkey(), config::wake_word().then_some(phrase.as_str()));
    face.send(FaceCmd::Enter { target: None });
    face.send(FaceCmd::Pose(Pose::Happy));
    face.send(FaceCmd::SayReachable(text));
    leave_after(face, shared, HERE_FOR);
}

/// Pure: "I'm already here! Press Win+Shift+F, say “Hey Foxy”, or click me." (only what works right now).
fn here_text(hotkey: &str, phrase: Option<&str>) -> String {
    match (hotkey.trim(), phrase.map(str::trim).filter(|p| !p.is_empty())) {
        ("", _) => t(Msg::RelaunchClick).to_string(),
        (key, Some(phrase)) => tf(Msg::RelaunchVoice, &[("key", &key), ("phrase", &phrase)]),
        (key, None) => tf(Msg::RelaunchKey, &[("key", &key)]),
    }
}

/// No model key: say so and open Settings.
fn need_model(face: &Face, shared: &Arc<Shared>, prefix: &str) {
    face.send(FaceCmd::Log(format!("✗ {}", t(Msg::NoModelYet))));
    announce(face, shared, Pose::Ask, &format!("{prefix}{}", t(Msg::NeedModel)));
    open_settings(face, shared);
}

fn open_settings(face: &Face, shared: &Shared) {
    face.send(FaceCmd::VoiceModels(voice_models(shared)));
    face.send(FaceCmd::ShowSettings(config::current(face)));
}

/// Store what the Settings (or welcome) window sent and apply what can change live. Returns false on failure.
fn apply_settings(face: &Face, s: &Settings) -> bool {
    match config::save(&config::changes(s)) {
        Ok(()) => {
            foxy_face::set_fox_size(s.fox_size);
            config::apply_language();
            // The General tab's shared-cursor switch is saved; the mode still decides while it is not "Ask first".
            apply_mode(config::mode());
            face.send(FaceCmd::Restyle);
            if !s.hotkey.is_empty() && s.hotkey != face.hotkey() {
                face.send(FaceCmd::SetHotkey(s.hotkey.clone()));
            }
            if !s.voice_hotkey.is_empty() && s.voice_hotkey != face.voice_hotkey() {
                face.send(FaceCmd::SetVoiceHotkey(s.voice_hotkey.clone()));
            }
            true
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ {}", tf(Msg::SaveFailed, &[("error", &e)]))));
            false
        }
    }
}

/// "Settings saved" in the chat and in Foxy's bubble.
fn settings_saved(face: &Face, shared: &Arc<Shared>) {
    face.send(FaceCmd::Log(format!("✓ {}", t(Msg::SettingsSaved))));
    let text = match config::model() {
        Some(cfg) => tf(Msg::SavedThinkWith, &[("model", &cfg.model)]),
        None => t(Msg::SavedNeedKey).to_string(),
    };
    announce(face, shared, Pose::Happy, &text);
}

/// List the models at the endpoint in `s` (typed values over saved ones) and send the list to the face.
fn probe_models(face: &Face, id: u32, s: &Settings) {
    let (models, ms) = match config::model_with(&config::changes(s)) {
        None => (Err(t(Msg::NeedKeyFirst).to_string()), 0),
        Some(cfg) => match models::list(&cfg.base_url, &cfg.api_key) {
            Ok((ids, ms)) => (Ok(models::chat_models(&ids, models::kind(&cfg.base_url))), ms),
            Err(e) => (Err(e), 0),
        },
    };
    face.send(FaceCmd::Models(ModelList { id, models, ms }));
}

/// The main thread's job: turn UI events into actions.
fn route_events(
    face: &Face,
    shared: &Arc<Shared>,
    takeover: &Takeover,
    tasks: &Sender<(String, bool)>,
    events_tx: &Sender<FaceEvent>,
    events: Receiver<FaceEvent>,
) {
    let mut take: Option<Take> = None;
    for ev in events {
        match ev {
            FaceEvent::Submit(text) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let voice = shared.from_voice.swap(false, Ordering::SeqCst);
                let source = if voice { shared.take_source.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or(Source::Speech) } else { Source::Typed };
                if text.eq_ignore_ascii_case("/settings") {
                    open_settings(face, shared);
                } else if text.eq_ignore_ascii_case("/new") && !shared.busy.load(Ordering::SeqCst) {
                    shared.memory.lock().unwrap_or_else(PoisonError::into_inner).turns.clear();
                    face.send(FaceCmd::Log(format!("· {}", t(Msg::NewConversation))));
                } else if shared.running.load(Ordering::SeqCst) {
                    interject(face, shared, &text, source);
                } else if interrupts::idle_words(face, shared, &text, source) {
                    // "continue" after a stop, "yes" to the request lined up next: handled.
                } else if shared.demo.load(Ordering::SeqCst) {
                    // The demo plays on its own; a real request waits until it is over.
                    face.send(FaceCmd::SetInput(text));
                } else if config::model().is_none() {
                    need_model(face, shared, "");
                } else {
                    foxy_voice::speak::stop();
                    face.send(FaceCmd::Log(format!("you: {text}")));
                    let _ = tasks.send((text, voice));
                }
            }
            FaceEvent::Approval { id, allow } => {
                if let Some(tx) = shared.approvals.lock().unwrap_or_else(PoisonError::into_inner).remove(&id) {
                    let _ = tx.send(allow);
                }
            }
            FaceEvent::StopRequested => stop_task(face, shared, takeover),
            FaceEvent::Queue(text) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                if shared.running.load(Ordering::SeqCst) {
                    face.send(FaceCmd::Log(format!("you: {text}")));
                    let v = foxy_brain::interrupt::Verdict { intent: foxy_brain::interrupt::Intent::Queue, text, sure: true };
                    let fx = shared.control.with(|s| s.heard(&v, Source::Typed, Instant::now()));
                    apply(face, shared, fx);
                } else {
                    let _ = events_tx.send(FaceEvent::Submit(text));
                }
            }
            FaceEvent::Resume => {
                let fx = shared.control.with(|s| s.give_back());
                takeover.give_back();
                apply(face, shared, fx);
            }
            FaceEvent::Unqueue(i) => {
                shared.control.with(|s| s.unqueue(i));
                send_view(face, shared);
            }
            FaceEvent::DoNow(i) => {
                let fx = shared.control.with(|s| s.do_now(i));
                apply(face, shared, fx);
            }
            FaceEvent::VoiceStart { hands_free } => {
                interrupts::duck(shared);
                if take.is_none() {
                    take = start_take(face, shared, events_tx, hands_free);
                }
            }
            FaceEvent::VoiceHandsFree => {
                if let Some(t) = &take {
                    t.hands_free.store(true, Ordering::SeqCst);
                }
            }
            FaceEvent::VoiceStop => match take.take() {
                Some(t) => {
                    shared.transcribing.store(true, Ordering::SeqCst);
                    end_take(shared);
                    face.send(FaceCmd::Mic(Mic::Transcribing));
                    let (face, shared, events) = (face.clone(), shared.clone(), events_tx.clone());
                    std::thread::spawn(move || {
                        transcribe_and_send(t.rec, t.by_speech, &face, &shared, &events);
                        // A first take may have just installed the voice engine the wake word needs.
                        set_wake_word(&face, &shared, &events, config::wake_word());
                    });
                }
                None => mic_idle(face, shared),
            },
            FaceEvent::VoiceCancel => {
                // Dropping the recorder discards the audio.
                if take.take().is_some_and(|t| t.by_speech) {
                    shared.false_starts.fetch_add(1, Ordering::SeqCst);
                }
                end_take(shared);
                // Nothing was said: the task goes on (a spoken reply that was turned down comes back).
                shared.control.with(|s| s.release(None));
                interrupts::unduck(shared);
                send_view(face, shared);
                mic_idle(face, shared);
            }
            FaceEvent::HotkeyTap => {}
            FaceEvent::OpenSettings => open_settings(face, shared),
            FaceEvent::SaveSettings(s) => {
                if apply_settings(face, &s) {
                    // A new phrase or sensitivity applies at once: the listener starts again with it.
                    let wanted = (s.wake_phrase.clone(), s.wake_sensitivity);
                    if *shared.wake_for.lock().unwrap_or_else(PoisonError::into_inner) != wanted {
                        set_wake_word(face, shared, events_tx, false);
                    }
                    set_wake_word(face, shared, events_tx, s.wake_word);
                    if !s.speak_replies {
                        foxy_voice::speak::stop();
                    }
                    settings_saved(face, shared);
                }
            }
            FaceEvent::NewChat => {
                shared.memory.lock().unwrap_or_else(PoisonError::into_inner).turns.clear();
                foxy_voice::speak::stop();
            }
            FaceEvent::SetMode(m) => set_mode(face, m),
            FaceEvent::VoiceModel { id, download } => {
                if download {
                    start_model_download(face, shared, &id);
                } else {
                    delete_model(face, shared, &id);
                }
            }
            FaceEvent::CancelVoiceModel => shared.model_cancel.store(true, Ordering::SeqCst),
            FaceEvent::OllamaList => {
                let (face, shared) = (face.clone(), shared.clone());
                std::thread::spawn(move || ollama_list(&face, &shared));
            }
            FaceEvent::OllamaPull(model) => start_ollama_pull(face, shared, model),
            FaceEvent::StopSpeaking => foxy_voice::speak::stop(),
            FaceEvent::Demo => start_demo(face, shared),
            FaceEvent::ProbeModels { id, settings } => {
                let face = face.clone();
                std::thread::spawn(move || probe_models(&face, id, &settings));
            }
            FaceEvent::SignIn { id, provider } => {
                let face = face.clone();
                std::thread::spawn(move || {
                    let result = crate::signin::run(id, &provider).map(foxy_face::Secret);
                    face.send(FaceCmd::SignedIn { id, result });
                });
            }
            FaceEvent::CancelSignIn(id) => crate::signin::cancel(id),
            FaceEvent::FindLocal => {
                let face = face.clone();
                std::thread::spawn(move || face.send(FaceCmd::LocalServers(models::find_local())));
            }
            FaceEvent::Welcome { name, settings } => {
                let saved = settings.as_ref().is_some_and(|s| apply_settings(face, s));
                shared.demo.store(false, Ordering::SeqCst);
                if saved {
                    set_wake_word(face, shared, events_tx, config::wake_word());
                }
                let hello = if name.is_empty() { t(Msg::Hi).to_string() } else { tf(Msg::HiName, &[("name", &name)]) };
                let text = if saved || config::model().is_some() {
                    format!("{hello} {}", face_gestures(face))
                } else {
                    format!("{hello} {}", t(Msg::AddKeyWhenReady))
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

/// After this many takes started by plain speech hear nothing, speech stops pausing the task.
const FALSE_STARTS: u8 = 2;

/// Stop the running task (the Stop button, the tray): cancel it and withdraw what it asked. It stays resumable.
fn stop_task(face: &Face, shared: &Arc<Shared>, takeover: &Takeover) {
    let fx = shared.control.with(|s| s.stop_pressed());
    apply(face, shared, fx);
    // Also when the state says nothing runs (the very start or end of a task): Stop always stops.
    interrupts::abort(face, shared, takeover);
}

/// A voice note that ends a take ("I didn't hear anything"): in the chat if it is open, else in Foxy's bubble
/// (and he leaves after it, unless a task keeps him).
fn voice_note(face: &Face, shared: &Arc<Shared>, note: &str) {
    if foxy_face::chat_open() {
        face.send(FaceCmd::MicNote(note.into()));
    } else {
        announce(face, shared, Pose::Puzzled, note);
    }
}

/// Progress while a take is handled (the first-use download): the chat's voice line, or Foxy's bubble.
fn voice_status(face: &Face, status: &str) {
    if foxy_face::chat_open() {
        face.send(FaceCmd::MicNote(status.into()));
    } else {
        face.send(FaceCmd::Say(status.into()));
    }
}

/// Turn the wake word listener on or off. Starting it may first download its small model (when the speech engine
/// is already here); until the speech engine is installed, it waits.
fn set_wake_word(face: &Face, shared: &Arc<Shared>, events: &Sender<FaceEvent>, on: bool) {
    if !on {
        let listener = shared.wake.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(listener); // releases the microphone (outside the lock: it waits for the capture thread)
        return;
    }
    if shared.wake.lock().unwrap_or_else(PoisonError::into_inner).is_some() || foxy_voice::local::installed().is_none() || shared.wake_starting.swap(true, Ordering::SeqCst) {
        return;
    }
    let (face, shared, events) = (face.clone(), shared.clone(), events.clone());
    let _ = std::thread::Builder::new().name("foxy-wake-start".into()).spawn(move || {
        if let Err(e) = start_wake_word(&face, &shared, events) {
            face.send(FaceCmd::Log(format!("✗ {}", tf(Msg::WakeFailed, &[("error", &format!("{e:#}"))]))));
        }
        shared.wake_starting.store(false, Ordering::SeqCst);
    });
}

fn start_wake_word(face: &Face, shared: &Arc<Shared>, events: Sender<FaceEvent>) -> Result<()> {
    if foxy_voice::wake::model_folder().is_none() {
        let mb = foxy_voice::wake::download_size() as f64 / 1e6;
        face.send(FaceCmd::Log(format!("· {}", tf(Msg::WakeDownload, &[("mb", &format!("{mb:.0}"))]))));
        foxy_voice::wake::install(&mut |_, _| {})?;
    }
    let (face2, shared2) = (face.clone(), shared.clone());
    let (phrase, sensitivity) = wake_setting();
    let listener = foxy_voice::wake::Listener::start_for(&phrase, sensitivity, move |heard| on_heard(&face2, &shared2, &events, heard))?;
    // Turned off while it was starting: drop it again.
    if config::wake_word() {
        *shared.wake.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
        *shared.wake_for.lock().unwrap_or_else(PoisonError::into_inner) = (phrase, sensitivity);
    }
    Ok(())
}

/// The wake phrase and sensitivity saved now.
fn wake_setting() -> (String, u8) {
    (
        foxy_voice::keyword::phrase_from(config::get("FOXY_WAKE_PHRASE").as_deref()),
        foxy_voice::keyword::sensitivity_from(config::get("FOXY_WAKE_SENSITIVITY").as_deref()),
    )
}

/// The listener heard "Foxy" (always a take), or someone starting to talk (only while a task runs: its next
/// action holds at once, and a take starts if it goes on). Runs on the listener's thread, so it only flips state.
fn on_heard(face: &Face, shared: &Shared, events: &Sender<FaceEvent>, heard: foxy_voice::wake::Heard) {
    use foxy_voice::wake::Heard;
    let now = Instant::now();
    // Plain speech holds a task only when it may be the user: not while Foxy speaks (his own voice, without echo
    // cancellation), not while other audio plays (a call, music, a video), not after two false starts.
    let speech_holds = || {
        shared.running.load(Ordering::SeqCst)
            && shared.control.gate() != Gate::Pause
            && shared.false_starts.load(Ordering::SeqCst) < FALSE_STARTS
            && !foxy_voice::speak::speaking()
            && !foxy_voice::audio::media_playing()
    };
    let (audio, by_speech) = match heard {
        Heard::Wake(a) => {
            // "Foxy" said by Foxy himself (a spoken reply naming him) is not the user.
            if foxy_voice::speak::says_now(&wake_setting().0) {
                return;
            }
            shared.control.with(|s| s.hold(HoldBy::Wake, now));
            (a, false)
        }
        Heard::Onset => {
            if speech_holds() {
                shared.control.with(|s| s.hold(HoldBy::Speech, now));
            }
            return;
        }
        Heard::Quiet => {
            // Only a cough, a click, a word: the hold goes (unless a take is listening by now).
            if !shared.taking.load(Ordering::SeqCst) && !shared.transcribing.load(Ordering::SeqCst) {
                shared.control.with(|s| s.release(Some(HoldBy::Speech)));
            }
            return;
        }
        Heard::Speech(a) => {
            if !speech_holds() {
                return;
            }
            shared.control.with(|s| s.hold(HoldBy::Speech, now));
            (a, true)
        }
    };
    *shared.heard.lock().unwrap_or_else(PoisonError::into_inner) = Some((audio, by_speech));
    face.send(FaceCmd::WakeUp);
    let _ = events.send(FaceEvent::VoiceStart { hands_free: true });
}

/// The take is over (stopped or dropped): the wake word listens again.
fn end_take(shared: &Shared) {
    shared.taking.store(false, Ordering::SeqCst);
    if let Some(w) = shared.wake.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        w.mute(false);
    }
}

/// A voice take being recorded. `hands_free`: it ends by itself after a pause (see [`watch_take`]).
/// `by_speech`: plain speech started it, during a task.
struct Take {
    rec: foxy_voice::Recorder,
    hands_free: Arc<AtomicBool>,
    by_speech: bool,
}

/// Tell the face the mic is idle: off, or still busy with the last take.
fn mic_idle(face: &Face, shared: &Shared) {
    let busy = shared.transcribing.load(Ordering::SeqCst);
    face.send(FaceCmd::Mic(if busy { Mic::Transcribing } else { Mic::Off }));
}

/// A take started by plain speech already holds this much of it.
fn lead_of(by_speech: bool, pre_roll: &[i16]) -> Duration {
    if by_speech { Duration::from_millis(pre_roll.len() as u64 * 1000 / u64::from(foxy_voice::SAMPLE_RATE)) } else { Duration::ZERO }
}

/// Open the microphone for a new take (one at a time: none while the last one is still being transcribed). A
/// take started by the listener begins with what it heard. A running task waits while the user talks.
fn start_take(face: &Face, shared: &Arc<Shared>, events: &Sender<FaceEvent>, hands_free: bool) -> Option<Take> {
    let heard = shared.heard.lock().unwrap_or_else(PoisonError::into_inner).take();
    let from_wake = heard.is_some();
    let (pre_roll, by_speech) = heard.unwrap_or_default();
    if shared.transcribing.load(Ordering::SeqCst) {
        mic_idle(face, shared);
        return None;
    }
    let lead = lead_of(by_speech, &pre_roll);
    let rec = match foxy_voice::Recorder::start_with(pre_roll) {
        Ok(r) => r,
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ {}", tf(Msg::NoMic, &[("error", &format!("{e:#}"))]))));
            voice_note(face, shared, t(Msg::NoMicNote));
            face.send(FaceCmd::Mic(Mic::Off));
            return None;
        }
    };
    shared.taking.store(true, Ordering::SeqCst);
    if let Some(w) = shared.wake.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        w.mute(true);
    }
    face.send(FaceCmd::Mic(Mic::Listening));
    if !by_speech {
        sound::play(Cue::Listen);
    }
    // A running task holds its next action while the user talks to Foxy (the wake word already held it; the
    // hotkey and the mic button hold it here). Plain speech (music, a video, someone in the room) only holds the
    // next action until its words are in: they count only if they are meant for Foxy (`for_foxy`).
    let now = Instant::now();
    let source = match (by_speech, from_wake) {
        (true, _) => Source::Speech,
        (false, true) => Source::Wake { at: now },
        (false, false) => Source::Hotkey { at: now },
    };
    if !by_speech {
        shared.control.with(|s| s.hold(if from_wake { HoldBy::Wake } else { HoldBy::Hotkey }, now));
    }
    *shared.take_source.lock().unwrap_or_else(PoisonError::into_inner) = Some(source);
    *shared.early.lock().unwrap_or_else(PoisonError::into_inner) = None;
    send_view(face, shared);
    *shared.speech_end.lock().unwrap_or_else(PoisonError::into_inner) = None;
    // Load the offline model while the user talks, so the text is ready the moment they stop.
    foxy_voice::warm_up();
    let flag = Arc::new(AtomicBool::new(hands_free));
    let (meter, watch_flag, face, shared, events) = (rec.meter(), flag.clone(), face.clone(), shared.clone(), events.clone());
    let _ = std::thread::Builder::new()
        .name("foxy-voice-watch".into())
        .spawn(move || watch_take(&meter, &watch_flag, lead, &face, &shared, &events));
    Some(Take { rec, hands_free: flag, by_speech })
}

/// While a take records: feed the mic button's level ring and, hands-free, end the take after a pause (or drop
/// it when nothing was said). Any take ends at [`foxy_voice::MAX_TAKE`].
/// `lead`: speech the take already holds (it then ends after a pause even if nothing more is said).
fn watch_take(meter: &foxy_voice::Meter, hands_free: &AtomicBool, lead: Duration, face: &Face, shared: &Arc<Shared>, events: &Sender<FaceEvent>) {
    use foxy_voice::Verdict;
    let started = Instant::now();
    let mut end = foxy_voice::EndOfSpeech::new();
    let step = Duration::from_millis(50);
    let mut at = Duration::ZERO;
    while at < lead {
        end.update(at, 0.1);
        at += step;
    }
    // Early end of turn: after a short silence the take so far is transcribed on the side; if no word came since
    // and the words read as finished, the take ends then instead of after the full pause.
    let (early_tx, early_rx) = mpsc::channel::<(Option<Duration>, String)>();
    let mut early_for: Option<Option<Duration>> = None;
    while meter.recording() {
        let level = meter.level();
        foxy_face::set_mic_level(level);
        let at = lead + started.elapsed();
        let verdict = end.update(at, level);
        let hands_free_now = hands_free.load(Ordering::SeqCst);
        if hands_free_now && end.spoke() && end.silence(at) >= foxy_voice::EARLY_AFTER && early_for != Some(end.last_voiced()) {
            early_for = Some(end.last_voiced());
            let (audio, tx, mark) = (meter.snapshot(), early_tx.clone(), end.last_voiced());
            std::thread::spawn(move || {
                if let Ok(raw) = foxy_voice::local::transcribe_samples(&audio, foxy_voice::SAMPLE_RATE) {
                    let _ = tx.send((mark, raw));
                }
            });
        }
        if let Ok((mark, raw)) = early_rx.try_recv()
            && hands_free_now
            && mark == end.last_voiced()
            && end.silence(at) >= foxy_voice::EARLY_AFTER
        {
            let (text, _) = heard_text(&raw);
            if !text.is_empty() && foxy_voice::sounds_complete(&text) {
                *shared.early.lock().unwrap_or_else(PoisonError::into_inner) = Some(raw);
                *shared.speech_end.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now().checked_sub(end.silence(at));
                let _ = events.send(FaceEvent::VoiceStop);
                break;
            }
        }
        let applies = verdict == Verdict::Full || hands_free_now;
        match verdict {
            Verdict::Done | Verdict::Full if applies => {
                *shared.speech_end.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now().checked_sub(end.silence(at));
                let _ = events.send(FaceEvent::VoiceStop);
                break;
            }
            Verdict::Nothing if applies => {
                voice_note(face, shared, t(Msg::HeardNothing));
                let _ = events.send(FaceEvent::VoiceCancel);
                break;
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    foxy_face::set_mic_level(0.0);
}

/// Voice: stop recording, turn speech into text on this PC, and send it like a typed request. With the chat open
/// the words land in its input for a moment first (a wrong word can still be fixed); with it closed they go out
/// at once and Foxy's bubble shows what he heard. The mic is idle again afterwards, whatever happened.
fn transcribe_and_send(rec: foxy_voice::Recorder, by_speech: bool, face: &Face, shared: &Arc<Shared>, events: &Sender<FaceEvent>) {
    let started = Instant::now();
    let early = shared.early.lock().unwrap_or_else(PoisonError::into_inner).take();
    let sent = match transcribe(rec, face, early) {
        // Speech that started by itself during a task: only words meant for Foxy reach the task.
        Ok((text, named)) if by_speech && !for_foxy(&text, named) => {
            face.send(FaceCmd::Log(format!("· {}: \u{201c}{}\u{201d}", t(Msg::HeardNothing), foxy_core::clip(&text, 60))));
            shared.control.with(|s| s.release(Some(HoldBy::Speech)));
            interrupts::unduck(shared);
            false
        }
        // Words to a running task go at once (no moment to fix a word: the task holds meanwhile).
        Ok((text, _)) if foxy_face::chat_open() && !shared.running.load(Ordering::SeqCst) => {
            shared.from_voice.store(true, Ordering::SeqCst);
            sound::play(Cue::Sent);
            face.send(FaceCmd::SetInput(text));
            std::thread::sleep(Duration::from_millis(600));
            face.send(FaceCmd::SendInput);
            true
        }
        Ok((text, _)) => {
            shared.from_voice.store(true, Ordering::SeqCst);
            sound::play(Cue::Sent);
            face.send(FaceCmd::Pose(Pose::Think));
            face.send(FaceCmd::Say(format!("\u{201c}{text}\u{201d}")));
            let _ = events.send(FaceEvent::Submit(text));
            true
        }
        Err(note) if by_speech => {
            face.send(FaceCmd::Log(format!("· {note}")));
            false
        }
        Err(note) => {
            voice_note(face, shared, note);
            false
        }
    };
    if !sent {
        // Nothing for the task: it goes on at once.
        shared.control.with(|s| s.release(None));
        interrupts::unduck(shared);
        send_view(face, shared);
    }
    if sent && std::env::var_os("FOXY_DEBUG").is_some() {
        let end = shared.speech_end.lock().unwrap_or_else(PoisonError::into_inner).take();
        let since = end.map_or(String::new(), |t| format!("{} ms from the last word to sent, ", t.elapsed().as_millis()));
        face.send(FaceCmd::Log(format!("· voice: {since}transcribed in {} ms", started.elapsed().as_millis())));
    }
    shared.transcribing.store(false, Ordering::SeqCst);
    face.send(FaceCmd::Mic(Mic::Off));
}

/// Words heard while a task runs, without the wake word, are for Foxy when they name him or read like a short
/// command to the PC (the local decision model, sure of it); TV, music and chatter are not.
fn for_foxy(text: &str, named: bool) -> bool {
    use foxy_brain::router::{Route, decide, words};
    use foxy_brain::interrupt::{Ctx, Intent, classify};
    if named || matches!(classify(text, &Ctx::default()).intent, Intent::Stop | Intent::Pause | Intent::Resume) {
        return true;
    }
    let d = decide(text, false);
    matches!(d.route, Route::Task | Route::Screen | Route::Visual) && d.route_p >= 0.8 && words(text).len() <= 12
}

/// The take's text (and whether it named Foxy), or a short note for the chat (details go to the log).
/// What the user said, the wake phrase cut ("Foxy, open Spotify." → "Open Spotify."), and whether they named Foxy.
fn heard_text(raw: &str) -> (String, bool) {
    let (phrase, _) = wake_setting();
    let stripped = foxy_voice::wake::strip_wake_phrase(raw, &phrase);
    let low = raw.to_lowercase();
    let named = stripped.trim() != raw.trim() || low.contains("foxy") || low.contains(&phrase.to_lowercase());
    (stripped.trim().to_string(), named)
}

fn transcribe(rec: foxy_voice::Recorder, face: &Face, early: Option<String>) -> Result<(String, bool), &'static str> {
    // Transcribed during the pause that ended the take: nothing to wait for.
    if let Some(raw) = early {
        drop(rec);
        let (text, named) = heard_text(&raw);
        return if text.is_empty() { Err(t(Msg::DidntCatch)) } else { Ok((text, named)) };
    }
    let wav = match rec.stop() {
        Ok(w) => w,
        Err(e) if e.downcast_ref::<foxy_voice::NoSpeech>().is_some() => {
            face.send(FaceCmd::Log(format!("· {}", t(Msg::HeardNothing))));
            return Err(t(Msg::HeardNothing));
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ {}: {e:#}", t(Msg::RecordingFailed))));
            return Err(t(Msg::RecordingFailed));
        }
    };
    if foxy_voice::local::installed().is_none() && !download_voice(face) {
        return Err(t(Msg::VoiceNotReady));
    }
    match foxy_voice::transcribe(&wav).map(|t| heard_text(&t)) {
        Ok((text, named)) if !text.trim().is_empty() => Ok((text.trim().to_string(), named)),
        Ok(_) => {
            face.send(FaceCmd::Log(format!("· {}", t(Msg::DidntCatch))));
            Err(t(Msg::DidntCatch))
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ {}: {e:#}", t(Msg::SpeechFailed))));
            Err(t(Msg::SpeechFailed))
        }
    }
}

/// Where the offline voice engine stands now.
fn voice_engine() -> VoiceEngine {
    match foxy_voice::local::installed() {
        Some(_) => VoiceEngine::Ready,
        None => VoiceEngine::NotDownloaded { mb: foxy_voice::local::download_size() / 1_000_000 },
    }
}

/// A portable Foxy's first take: download the voice engine once, showing progress. False on failure.
fn download_voice(face: &Face) -> bool {
    let mb = foxy_voice::local::download_size() / 1_000_000;
    face.send(FaceCmd::Log(format!("· {}", tf(Msg::VoiceDownload, &[("mb", &mb)]))));
    face.send(FaceCmd::VoiceEngine(VoiceEngine::Downloading { percent: 0 }));
    voice_status(face, t(Msg::VoiceGetting));
    let mut last = 0;
    let result = foxy_voice::local::install(&mut |done, total| {
        let pct = (done * 100 / total.max(1)).min(99);
        if pct >= last + 5 {
            last = pct - pct % 5;
            face.send(FaceCmd::VoiceEngine(VoiceEngine::Downloading { percent: last as u8 }));
            voice_status(face, &tf(Msg::VoiceGettingPct, &[("percent", &last)]));
        }
    });
    face.send(FaceCmd::VoiceEngine(voice_engine()));
    match result {
        Ok(_) => {
            face.send(FaceCmd::Log(format!("✓ {}", t(Msg::VoiceReady))));
            // The chat's status once the download is done and the take itself is being transcribed.
            voice_status(face, t(Msg::Transcribing));
            true
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ {}", tf(Msg::VoiceFailed, &[("error", &format!("{e:#}"))]))));
            false
        }
    }
}

/// Owns the screen reader and runs tasks one by one, each with the model settings of that moment.
fn agent_worker(host: AppHost, tasks: Receiver<(String, bool)>) {
    let mut eyes = match foxy_eyes::Eyes::new() {
        Ok(e) => e,
        Err(e) => {
            host.face.send(FaceCmd::Log(tf(Msg::CantReadScreen, &[("error", &e)])));
            return;
        }
    };
    // Foxy stays on screen after an answer long enough to read it, but the worker is free at once: a follow-up
    // request starts right away (Foxy then simply stays).
    let mut leave_at: Option<Instant> = None;
    loop {
        let (goal, from_voice) = match leave_at {
            Some(at) => match tasks.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(g) => g,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    leave_at = None;
                    if !host.shared.busy.load(Ordering::SeqCst) {
                        host.face.send(FaceCmd::Leave);
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match tasks.recv() {
                Ok(g) => g,
                Err(_) => break,
            },
        };
        leave_at = None;
        let face = &host.face;
        // Built per task (cheap), so a model saved in Settings applies to the next request.
        let Some(cfg) = config::model() else {
            need_model(face, &host.shared, "");
            continue;
        };
        let client = Client::new(cfg);
        host.shared.busy.store(true, Ordering::SeqCst);
        host.shared.control.with(|s| s.start(&goal));
        *host.shared.progress.lock().unwrap_or_else(PoisonError::into_inner) = interrupts::Progress::default();
        host.shared.false_starts.store(0, Ordering::SeqCst);
        host.shared.running.store(true, Ordering::SeqCst);
        send_view(&host.face, &host.shared);
        face.send(FaceCmd::Busy(true));
        face.send(FaceCmd::Enter { target: foxy_eyes::target_window().map(|w| w.rect) });
        // The take-over watch (Esc, Stop) runs from the first moment of the task, also during the first model
        // call and for answers that never act.
        host.takeover.share(foxy_core::ghost::enabled());
        host.takeover.arm(true);
        // Guide mode: Foxy shows the way and the user acts (acting tools are also refused, see `apply_mode`).
        let asked = if config::mode() == Mode::Guide { format!("{goal}\n\n({})", GUIDE_NOTE) } else { goal.clone() };
        let mut out = foxy_brain::run_task(&asked, &client, &mut eyes, &host, &host.takeover);
        host.shared.running.store(false, Ordering::SeqCst);
        // What comes next: a request lined up behind this one, a replacement, or (after a stop) the offer to
        // start the next one; a stopped task stays resumable for a while.
        let stopped = !out.success && (host.takeover.taken_over() || host.shared.control.view().phase == foxy_core::ControlPhase::Stopping);
        let next = host.shared.control.with(|s| s.finish(stopped, Instant::now()));
        host.takeover.arm(false);
        if host.takeover.taken_over() && !out.success {
            out.summary = format!("{} {}", out.summary.trim_end(), t(Msg::SayContinue));
        }
        host.shared.memory.lock().unwrap_or_else(PoisonError::into_inner).remember(&goal, &out.summary);
        // Foxy's cursor overlay (shown by his first action, see `driving`) goes when the task ends.
        let acted = host.overlay.swap(false, Ordering::SeqCst);
        if acted {
            face.send(FaceCmd::CursorSkin(false));
        }
        // A sound when something was done on the PC or the request was spoken (never for a typed chat reply).
        if acted || from_voice {
            sound::play(if out.success { Cue::Done } else { Cue::Error });
        }
        if config::get("FOXY_SPEAK_REPLIES").is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on")) {
            foxy_voice::speak::say(&out.summary);
        }
        face.send(FaceCmd::Pose(if out.success { Pose::Happy } else { Pose::Puzzled }));
        face.send(FaceCmd::Say(out.summary.clone()));
        face.send(FaceCmd::Log(format!("{} {}", if out.success { "✓" } else { "✗" }, out.summary)));
        let secs = format!("{:.1}", out.seconds);
        let steps = if out.steps == 1 { tf(Msg::StepsOne, &[("s", &secs)]) } else { tf(Msg::StepsMany, &[("n", &out.steps), ("s", &secs)]) };
        face.send(FaceCmd::Log(format!("· {steps}")));
        face.send(FaceCmd::Busy(false));
        host.shared.busy.store(false, Ordering::SeqCst);
        apply(face, &host.shared, next);
        // A failed or long task gets a short reflection once Foxy is idle (skipped if a new task starts).
        foxy_brain::learn::reflect_when_idle(std::sync::Arc::new(client));
        // Foxy answers in his own bubble (the chat stays closed unless the user opened it) and leaves once it
        // has been on screen long enough to read.
        leave_at = Some(Instant::now() + reading_time(&out.summary));
    }
}

/// Told to the model with each request in Guide mode.
const GUIDE_NOTE: &str = "Guide mode: do not act on the PC. Show the user where to click and what to do, one step at a time; they do it themselves.";

/// Make `mode` take effect for the next steps: Background never moves the user's mouse (Foxy's own pointer),
/// Drive uses the user's real mouse and keyboard, Guide refuses every acting tool (FOXY_READ_ONLY) and only shows
/// the way; Ask first follows the saved settings. Approvals are never turned off by a mode.
fn apply_mode(mode: Mode) {
    let shared_cursor = match mode {
        Mode::Background => Some("1".to_string()),
        Mode::Drive => Some("0".to_string()),
        Mode::AskFirst | Mode::Guide => config::saved_value("FOXY_SHARED_CURSOR"),
    };
    let read_only = if mode == Mode::Guide { Some("1".to_string()) } else { config::saved_value("FOXY_READ_ONLY") };
    // SAFETY: Rust documents `set_var`/`remove_var` as always safe on Windows (the OS serialises access).
    unsafe {
        for (name, v) in [("FOXY_SHARED_CURSOR", shared_cursor), ("FOXY_READ_ONLY", read_only), ("FOXY_MODE", Some(mode.code().to_string()))] {
            match v {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// The chat header's switch: save the mode, apply it, and show it.
fn set_mode(face: &Face, mode: Mode) {
    let value = (mode != Mode::default()).then(|| mode.code().to_string());
    if let Err(e) = config::save(&[("FOXY_MODE", value)]) {
        face.send(FaceCmd::Log(format!("✗ {}", tf(Msg::SaveFailed, &[("error", &e)]))));
    }
    apply_mode(mode);
    face.send(FaceCmd::Mode(mode));
}

/// The offline speech models as Settings shows them.
fn voice_models(shared: &Shared) -> Vec<VoiceModelInfo> {
    use foxy_voice::models::{self, Speed};
    let job = shared.model_job.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let err = shared.model_error.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let chosen = models::chosen().id;
    models::CATALOG
        .iter()
        .map(|m| VoiceModelInfo {
            id: m.id.into(),
            name: m.name.into(),
            languages: m.languages.iter().map(|l| l.to_string()).collect(),
            mb: m.download_bytes().div_ceil(1_000_000),
            speed: match m.speed {
                Speed::Fastest => 0,
                Speed::Fast => 1,
                Speed::Slower => 2,
            },
            downloaded: models::is_downloaded(m),
            bundled: models::is_bundled(m),
            chosen: m.id == chosen,
            progress: job.as_ref().filter(|(id, _)| id == m.id).map(|(_, p)| *p),
            error: err.as_ref().filter(|(id, _)| id == m.id).map(|(_, e)| e.clone()),
        })
        .collect()
}

/// Download a speech model in the background, with progress in Settings (one at a time; Cancel keeps the
/// partial file so the next try resumes).
fn start_model_download(face: &Face, shared: &Arc<Shared>, id: &str) {
    let Some(m) = foxy_voice::models::by_id(id) else { return };
    {
        let mut job = shared.model_job.lock().unwrap_or_else(PoisonError::into_inner);
        if job.is_some() {
            return;
        }
        *job = Some((m.id.to_string(), 0));
    }
    *shared.model_error.lock().unwrap_or_else(PoisonError::into_inner) = None;
    shared.model_cancel.store(false, Ordering::SeqCst);
    face.send(FaceCmd::VoiceModels(voice_models(shared)));
    let (face, shared) = (face.clone(), shared.clone());
    std::thread::spawn(move || {
        let mut last = 0u64;
        let result = foxy_voice::models::download(
            m,
            &mut |done, total| {
                let pct = (done * 100 / total.max(1)).min(99);
                if pct != last {
                    last = pct;
                    *shared.model_job.lock().unwrap_or_else(PoisonError::into_inner) = Some((m.id.to_string(), pct as u8));
                    face.send(FaceCmd::VoiceModels(voice_models(&shared)));
                }
            },
            &shared.model_cancel,
        );
        *shared.model_job.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if let Err(e) = result
            && e.downcast_ref::<foxy_voice::fetch::Cancelled>().is_none()
        {
            *shared.model_error.lock().unwrap_or_else(PoisonError::into_inner) = Some((m.id.to_string(), tf(Msg::VoiceFailed, &[("error", &format!("{e:#}"))])));
        }
        face.send(FaceCmd::VoiceModels(voice_models(&shared)));
        face.send(FaceCmd::VoiceEngine(voice_engine()));
    });
}

/// Delete a downloaded speech model (never the one in use, nor one that came with the installer).
fn delete_model(face: &Face, shared: &Shared, id: &str) {
    let Some(m) = foxy_voice::models::by_id(id) else { return };
    if m.id == foxy_voice::models::chosen().id || foxy_voice::models::is_bundled(m) {
        return;
    }
    if let Err(e) = foxy_voice::models::delete(m) {
        *shared.model_error.lock().unwrap_or_else(PoisonError::into_inner) = Some((m.id.to_string(), format!("{e:#}")));
    }
    face.send(FaceCmd::VoiceModels(voice_models(shared)));
}

/// Ollama's API root: the saved endpoint when it is Ollama, else its usual address.
fn ollama_root() -> String {
    let base = config::get("FOXY_BASE_URL").filter(|b| b.contains(":11434")).unwrap_or_else(|| "http://localhost:11434/v1".into());
    models::ollama_root(&base)
}

/// Tell Settings what Ollama has (or that it isn't running).
fn ollama_list(face: &Face, shared: &Shared) {
    let found = models::ollama_models(&ollama_root());
    let info = {
        let mut o = shared.ollama.lock().unwrap_or_else(PoisonError::into_inner);
        *o = match (found, o.take()) {
            (Some(models), prev) => Some(OllamaInfo { models, ..prev.unwrap_or_default() }),
            (None, Some(prev)) if prev.pulling.is_some() => Some(prev),
            (None, _) => None,
        };
        o.clone()
    };
    face.send(FaceCmd::Ollama(info));
}

/// Pull a model into Ollama with progress in Settings.
fn start_ollama_pull(face: &Face, shared: &Arc<Shared>, model: String) {
    {
        let mut o = shared.ollama.lock().unwrap_or_else(PoisonError::into_inner);
        let info = o.get_or_insert_with(OllamaInfo::default);
        if info.pulling.is_some() {
            return;
        }
        info.pulling = Some((model.clone(), 0));
        info.error = None;
        face.send(FaceCmd::Ollama(Some(info.clone())));
    }
    let (face, shared) = (face.clone(), shared.clone());
    std::thread::spawn(move || {
        let mut last = 0u8;
        let result = models::ollama_pull(&ollama_root(), &model, &mut |pct| {
            if pct != last {
                last = pct;
                let info = {
                    let mut o = shared.ollama.lock().unwrap_or_else(PoisonError::into_inner);
                    let info = o.get_or_insert_with(OllamaInfo::default);
                    info.pulling = Some((model.clone(), pct));
                    info.clone()
                };
                face.send(FaceCmd::Ollama(Some(info)));
            }
        });
        {
            let mut o = shared.ollama.lock().unwrap_or_else(PoisonError::into_inner);
            let info = o.get_or_insert_with(OllamaInfo::default);
            info.pulling = None;
            info.error = result.err();
        }
        ollama_list(&face, &shared);
    });
}

/// "See it work first": a short scripted run in the chat that needs no key and touches nothing on the PC.
fn start_demo(face: &Face, shared: &Arc<Shared>) {
    if shared.busy.load(Ordering::SeqCst) || shared.demo.swap(true, Ordering::SeqCst) {
        return;
    }
    let (face, shared) = (face.clone(), shared.clone());
    std::thread::spawn(move || {
        for step in demo_script() {
            if !shared.demo.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(step.0);
            face.send(step.1);
        }
        face.send(FaceCmd::Busy(false));
        face.send(FaceCmd::Leave);
        shared.demo.store(false, Ordering::SeqCst);
    });
}

/// The demo, as (wait before, command) pairs. Every line says it is a demo; nothing is clicked or typed.
fn demo_script() -> Vec<(Duration, FaceCmd)> {
    let ms = Duration::from_millis;
    let log = |s: String| FaceCmd::Log(s);
    vec![
        (ms(0), FaceCmd::ShowChat),
        (ms(200), log(format!("· {}", t(Msg::DemoIntro)))),
        (ms(400), log(format!("you: {}", t(Msg::DemoAsk)))),
        (ms(100), FaceCmd::Busy(true)),
        (ms(0), FaceCmd::Enter { target: None }),
        (ms(0), FaceCmd::Pose(Pose::Think)),
        (ms(1200), log(format!("· {}", t(Msg::DemoStep1)))),
        (ms(0), FaceCmd::Pose(Pose::Type)),
        (ms(1400), log(format!("· {}", t(Msg::DemoStep2)))),
        (ms(1400), log(format!("· {}", t(Msg::DemoStep3)))),
        (ms(0), FaceCmd::Pose(Pose::Curious)),
        (ms(1400), FaceCmd::Pose(Pose::Happy)),
        (ms(0), log(format!("✓ {}", t(Msg::DemoDone)))),
        (ms(0), FaceCmd::Say(t(Msg::DemoDone).to_string())),
        (ms(3500), FaceCmd::Pose(Pose::Peek)),
    ]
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
    fn only_words_meant_for_foxy_reach_a_running_task() {
        // Heard without the wake word (music, a video, someone in the room).
        for t in ["and that's why the economy grew last year", "I can't believe you did that", "thanks for watching"] {
            assert!(!for_foxy(t, false), "{t}");
        }
        assert!(for_foxy("stop", false));
        assert!(for_foxy("wait", false), "a hold-on from someone who didn't say Foxy still counts");
        assert!(for_foxy("close this tab", false));
        assert!(for_foxy("anything at all", true), "named");
    }

    #[test]
    fn speech_that_started_a_take_counts_as_its_beginning() {
        assert_eq!(lead_of(true, &vec![0; 16_000]), Duration::from_secs(1));
        assert_eq!(lead_of(false, &vec![0; 16_000]), Duration::ZERO, "after \"Foxy\" the user still has time to start");
    }

    #[test]
    fn gestures_name_all_three_and_the_voice_shortcut() {
        let g = gestures("Ctrl+Alt+F", "Ctrl+Alt+Space");
        assert!(g.contains("Tap Ctrl+Alt+F") && g.contains("double-tap") && g.contains("hold"));
        assert!(g.contains("Ctrl+Alt+Space talks too"), "{g}");
        assert!(gestures("", "").contains("tray"));
        assert!(!gestures("Ctrl+Alt+F", "").contains("talks too"));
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
    fn the_demo_never_acts() {
        for (_, cmd) in demo_script() {
            assert!(
                !matches!(cmd, FaceCmd::Approve { .. } | FaceCmd::CursorSkin(_) | FaceCmd::SendInput | FaceCmd::Target(_)),
                "the demo only talks and poses"
            );
        }
    }

    #[test]
    fn the_relaunch_bubble_says_only_what_works() {
        foxy_core::i18n::set(foxy_core::i18n::Lang::En);
        let both = here_text("Win+Shift+F", Some("Hey Foxy"));
        assert!(both.contains("Win+Shift+F") && both.contains("Hey Foxy") && both.contains("click me"), "{both}");
        let key = here_text("Win+Shift+F", None);
        assert!(key.contains("Win+Shift+F") && !key.contains('“'), "{key}");
        assert_eq!(here_text("", Some("Foxy")), t(Msg::RelaunchClick));
        assert_eq!(here_text("Ctrl+Alt+F", Some("  ")), here_text("Ctrl+Alt+F", None));
    }

    #[test]
    fn reading_time_is_bounded() {
        assert_eq!(reading_time(""), Duration::from_millis(3000));
        assert_eq!(reading_time(&"x".repeat(1000)), Duration::from_millis(14000));
    }
}
