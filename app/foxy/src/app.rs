//! The normal Foxy app: tray, hotkey, popup, voice, mascot, Settings, and one agent worker.
//!
//! Threads: Foxy's face runs its own UI thread; this main thread routes events; one worker thread owns the
//! screen reader and runs tasks one at a time; voice (a level watcher per take, then the transcription), model
//! probes and saving run on short-lived threads. Voice is always offline (`foxy_voice::local`).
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
use foxy_face::{Face, FaceCmd, FaceEvent, Mic, ModelList, Settings, VoiceEngine};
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
    /// A voice take is being turned into text (one at a time).
    transcribing: AtomicBool,
    next_id: AtomicU64,
    memory: Mutex<Memory>,
}

/// What the agent sees of the app: Foxy's face plus approvals and questions routed through the router.
struct AppHost {
    face: Face,
    shared: Arc<Shared>,
    takeover: Takeover,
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
        }
    }
}

impl AppHost {
    /// The user's turn in the middle of a task (an approval or a question): their own pointer back and no
    /// take-over watch while they answer; Foxy's cursor and the watch return afterwards.
    fn users_turn<T>(&self, f: impl FnOnce() -> T) -> T {
        self.takeover.arm(false);
        self.face.send(FaceCmd::CursorSkin(false));
        let out = f();
        self.face.send(FaceCmd::CursorSkin(true));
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

    let host = AppHost { face: face.clone(), shared: shared.clone(), takeover: takeover.clone() };
    std::thread::Builder::new().name("foxy-agent".into()).spawn(move || agent_worker(host, tasks_rx))?;
    face.send(FaceCmd::VoiceEngine(voice_engine()));

    greet(&face, &shared);
    route_events(&face, &shared, &takeover, &tasks_tx, &events_tx, events_rx);
    face.join();
    Ok(0)
}

/// "Tap Ctrl+Alt+F for the quick bar, …" and the voice shortcut, or how to reach Foxy without a hotkey.
fn gestures(hotkey: &str, voice: &str) -> String {
    let mut g = if hotkey.is_empty() {
        "Click my tray icon to chat.".to_string()
    } else {
        format!("Tap {hotkey} for the quick bar, double-tap for the full chat, or hold it to talk.")
    };
    if !voice.is_empty() {
        g.push_str(&format!(" {voice} talks too: hold it, or tap and just speak."));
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
        need_model(face, shared, &format!("Hi {name}! "));
        return;
    }
    announce(face, shared, Pose::Peek, &format!("Hi {name}! {}", face_gestures(face)));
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
    face.send(FaceCmd::ShowSettings(config::current(face)));
}

fn open_settings(face: &Face) {
    face.send(FaceCmd::ShowSettings(config::current(face)));
}

/// Store what the Settings (or welcome) window sent and apply what can change live. Returns false on failure.
fn apply_settings(face: &Face, s: &Settings) -> bool {
    match config::save(&config::changes(s)) {
        Ok(()) => {
            foxy_face::set_fox_size(s.fox_size);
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

/// List the models at the endpoint in `s` (typed values over saved ones) and send the list to the face.
fn probe_models(face: &Face, id: u32, s: &Settings) {
    let (models, ms) = match config::model_with(&config::changes(s)) {
        None => (Err("Add an API key first".to_string()), 0),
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
    tasks: &Sender<String>,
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
            FaceEvent::VoiceStart { hands_free } => {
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
                    face.send(FaceCmd::Mic(Mic::Transcribing));
                    let (face, shared) = (face.clone(), shared.clone());
                    std::thread::spawn(move || transcribe_and_send(t.rec, &face, &shared));
                }
                None => mic_idle(face, shared),
            },
            FaceEvent::VoiceCancel => {
                take = None; // dropping the recorder discards the audio
                mic_idle(face, shared);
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
                    format!("{hello} {}", face_gestures(face))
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

/// A voice take being recorded. `hands_free`: it ends by itself after a pause (see [`watch_take`]).
struct Take {
    rec: foxy_voice::Recorder,
    hands_free: Arc<AtomicBool>,
}

/// Tell the face the mic is idle: off, or still busy with the last take.
fn mic_idle(face: &Face, shared: &Shared) {
    let busy = shared.transcribing.load(Ordering::SeqCst);
    face.send(FaceCmd::Mic(if busy { Mic::Transcribing } else { Mic::Off }));
}

/// Open the microphone for a new take (one at a time: none while the last one is still being transcribed).
fn start_take(face: &Face, shared: &Shared, events: &Sender<FaceEvent>, hands_free: bool) -> Option<Take> {
    if shared.transcribing.load(Ordering::SeqCst) {
        mic_idle(face, shared);
        return None;
    }
    let rec = match foxy_voice::Recorder::start() {
        Ok(r) => r,
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ I can't hear you: no microphone is available ({e:#}).")));
            face.send(FaceCmd::MicNote("No microphone: check Windows Settings › Privacy › Microphone".into()));
            face.send(FaceCmd::Mic(Mic::Off));
            return None;
        }
    };
    face.send(FaceCmd::Mic(Mic::Listening));
    if !shared.busy.load(Ordering::SeqCst) {
        face.send(FaceCmd::Pose(Pose::Curious)); // ears up, if he is on screen
    }
    // Load the offline model while the user talks, so the text is ready the moment they stop.
    foxy_voice::warm_up();
    let flag = Arc::new(AtomicBool::new(hands_free));
    let (meter, watch_flag, face, events) = (rec.meter(), flag.clone(), face.clone(), events.clone());
    let _ = std::thread::Builder::new().name("foxy-voice-watch".into()).spawn(move || watch_take(&meter, &watch_flag, &face, &events));
    Some(Take { rec, hands_free: flag })
}

/// While a take records: feed the mic button's level ring and, hands-free, end the take after a pause (or drop
/// it when nothing was said). Any take ends at [`foxy_voice::MAX_TAKE`].
fn watch_take(meter: &foxy_voice::Meter, hands_free: &AtomicBool, face: &Face, events: &Sender<FaceEvent>) {
    use foxy_voice::Verdict;
    let started = Instant::now();
    let mut end = foxy_voice::EndOfSpeech::new();
    while meter.recording() {
        let level = meter.level();
        foxy_face::set_mic_level(level);
        let verdict = end.update(started.elapsed(), level);
        let applies = verdict == Verdict::Full || hands_free.load(Ordering::SeqCst);
        match verdict {
            Verdict::Done | Verdict::Full if applies => {
                let _ = events.send(FaceEvent::VoiceStop);
                break;
            }
            Verdict::Nothing if applies => {
                face.send(FaceCmd::MicNote("I didn't hear anything".into()));
                let _ = events.send(FaceEvent::VoiceCancel);
                break;
            }
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    foxy_face::set_mic_level(0.0);
}

/// Voice: stop recording, turn speech into text on this PC, show it briefly so a wrong word can be fixed, then
/// send it like a typed request. The mic is idle again afterwards, whatever happened.
fn transcribe_and_send(rec: foxy_voice::Recorder, face: &Face, shared: &Shared) {
    match transcribe(rec, face) {
        Ok(text) => {
            face.send(FaceCmd::SetInput(text));
            std::thread::sleep(Duration::from_millis(600));
            face.send(FaceCmd::SendInput);
        }
        Err(note) => face.send(FaceCmd::MicNote(note.into())),
    }
    shared.transcribing.store(false, Ordering::SeqCst);
    face.send(FaceCmd::Mic(Mic::Off));
}

/// The take's text, or a short note for the chat (details go to the log).
fn transcribe(rec: foxy_voice::Recorder, face: &Face) -> Result<String, &'static str> {
    let wav = match rec.stop() {
        Ok(w) => w,
        Err(e) if e.downcast_ref::<foxy_voice::NoSpeech>().is_some() => {
            face.send(FaceCmd::Log("· I didn't hear anything.".into()));
            return Err("I didn't hear anything");
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ Recording failed: {e:#}")));
            return Err("Recording failed");
        }
    };
    if foxy_voice::local::installed().is_none() && !download_voice(face) {
        return Err("Voice isn't ready yet: talk again to retry");
    }
    match foxy_voice::transcribe(&wav) {
        Ok(text) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        Ok(_) => {
            face.send(FaceCmd::Log("· I didn't catch that.".into()));
            Err("I didn't catch that")
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ Speech recognition failed: {e:#}")));
            Err("Speech recognition failed")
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
    face.send(FaceCmd::Log(format!("· Getting voice ready: a one-time {mb} MB download…")));
    face.send(FaceCmd::VoiceEngine(VoiceEngine::Downloading { percent: 0 }));
    face.send(FaceCmd::MicNote("Getting voice ready…".into()));
    let mut last = 0;
    let result = foxy_voice::local::install(&mut |done, total| {
        let pct = (done * 100 / total.max(1)).min(99);
        if pct >= last + 5 {
            last = pct - pct % 5;
            face.send(FaceCmd::VoiceEngine(VoiceEngine::Downloading { percent: last as u8 }));
            face.send(FaceCmd::MicNote(format!("Getting voice ready… {last}%")));
        }
    });
    face.send(FaceCmd::VoiceEngine(voice_engine()));
    match result {
        Ok(_) => {
            face.send(FaceCmd::Log("✓ Voice is ready. It works offline from now on.".into()));
            face.send(FaceCmd::MicNote(TRANSCRIBING_NOTE.into()));
            true
        }
        Err(e) => {
            face.send(FaceCmd::Log(format!("✗ Couldn't get voice ready: {e:#}. Talk again to retry once you're online.")));
            false
        }
    }
}

/// The chat's status once the download is done and the take itself is being transcribed.
const TRANSCRIBING_NOTE: &str = "Transcribing…";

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
        // Foxy's orange cursor for the whole task, so the user always sees who is driving the mouse.
        face.send(FaceCmd::CursorSkin(true));
        let mut out = foxy_brain::run_task(&goal, &client, &mut eyes, &host, &host.takeover);
        host.takeover.arm(false);
        if host.takeover.taken_over() && !out.success {
            out.summary = format!("{} Say \"continue\" when you want me to pick it up again.", out.summary.trim_end());
        }
        host.shared.memory.lock().unwrap().remember(&goal, &out.summary);
        face.send(FaceCmd::CursorSkin(false));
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
    fn reading_time_is_bounded() {
        assert_eq!(reading_time(""), Duration::from_millis(3000));
        assert_eq!(reading_time(&"x".repeat(1000)), Duration::from_millis(14000));
    }
}
