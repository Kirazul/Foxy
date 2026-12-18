//! Foxy's face: the sneaky fox at the screen edges, his speech bubble, the approval card, the chat popup, the
//! Settings and first-run welcome windows, the tray icon, the global hotkeys (Foxy's and the voice shortcut) and
//! the orange cursor. Pure Win32/GDI/DWM on one UI thread.
//!
//! ```no_run
//! let (tx, rx) = std::sync::mpsc::channel();
//! let face = foxy_face::Face::start(tx)?;
//! face.send(foxy_face::FaceCmd::Enter { target: None });
//! face.send(foxy_face::FaceCmd::Say("On it.".into()));
//! # drop(rx); anyhow::Ok(())
//! ```
//!
//! All Foxy windows are excluded from screen capture so the agent never sees itself, unless the environment
//! variable `FOXY_SHOW_IN_CAPTURE=1` is set (streamer mode).

mod anim;
mod assets;
mod bubble;
mod card;
mod chatlog;
mod comp;
mod connect;
mod cursor;
mod edge;
mod gfx;
#[doc(hidden)]
pub mod guard;
mod hotkey;
mod fox;
mod hit;
mod ink;
mod md;
mod menu;
mod notice;
mod onboarding;
mod overlay;
#[doc(hidden)]
pub mod perf;
mod popup;
mod settings;
pub mod sound;
mod text;
mod theme;
mod tray;
mod ui;
mod win;

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub use cursor::{Standalone as CursorOverlay, restore_system_cursors, standalone as cursor_overlay};
pub use edge::{FoxSize, fox_size, set_fox_size};
pub use ink::start as start_ink_overlay;

/// What the app asks the face to do.
#[derive(Clone, Debug)]
pub enum FaceCmd {
    /// Foxy appears at the best edge near `target` (or the right edge at 45% height).
    Enter { target: Option<foxy_core::Rect> },
    /// The work moved: glide along the edge or switch edges (leave + enter).
    Target(foxy_core::Rect),
    /// Change mood (140 ms crossfade).
    Pose(foxy_core::Pose),
    /// Speech bubble, typed out; "" hides it.
    Say(String),
    /// Like `Say`, but the bubble stays a while and clicking it (or Foxy) opens the chat.
    SayReachable(String),
    /// Bye pose, anticipation, slide out.
    Leave,
    /// Approval card next to Foxy: Allow (Enter, default) / Deny (Esc). Answered with [`FaceEvent::Approval`].
    /// Requests made while a card is up wait their turn. Keys and clicks are ignored for the first 600 ms.
    Approve { id: u64, text: String },
    /// Withdraw approval request `id` without an answer (no [`FaceEvent`] is sent): its card is hidden if on
    /// screen (the next waiting request then shows), or dropped if still waiting. Unknown ids are ignored.
    CancelApproval(u64),
    /// Open the quick bar (or keep the full chat if it is open) and focus its input.
    ShowPopup,
    /// Open the full chat and focus its input.
    ShowChat,
    HidePopup,
    /// What the microphone is doing: the chat's mic button and status follow it. Answers every
    /// [`FaceEvent::VoiceStart`] and [`FaceEvent::VoiceStop`] (with [`Mic::Off`] when nothing was started).
    Mic(Mic),
    /// The wake word (or the user starting to talk) opened the mic. Nothing opens: the chat, if it is open, says
    /// "Listening…"; otherwise Foxy listens from the screen edge once [`FaceCmd::Mic`] says so.
    WakeUp,
    /// A short voice status line shown in the chat for a few seconds ("I didn't hear anything"), or the download
    /// progress while [`Mic::Transcribing`].
    MicNote(String),
    /// The offline speech engine's state, for Settings › Voice.
    VoiceEngine(VoiceEngine),
    /// Put text in the popup input (voice transcript).
    SetInput(String),
    /// Send what is in the popup input, as if the user pressed Enter (a voice transcript, after a short look).
    SendInput,
    /// Append a line to the popup's conversation log. The prefix picks the style: `you: ` / `> ` the user's
    /// request, `foxy: ` Foxy talking (serif), `✓ ` / `ok: ` a success, `✗ ` / `error: ` a failure,
    /// `? ` an approval request, anything else (optionally `· `) a step.
    Log(String),
    /// A task is running: show Stop in the popup.
    Busy(bool),
    /// Foxy's cursor overlay on/off: his own orange pointer with the shared cursor, else a halo and name tag
    /// following the real pointer. The user's pointer itself is never changed.
    CursorSkin(bool),
    /// Open the Settings window (or bring it forward) showing these values.
    ShowSettings(Settings),
    /// Models found at an endpoint: the answer to [`FaceEvent::ProbeModels`] (Settings and the welcome window).
    Models(ModelList),
    /// Register a new global hotkey ("Ctrl+Alt+F"). On failure the old one stays and Settings shows why.
    SetHotkey(String),
    /// Register a new voice shortcut ("Ctrl+Alt+Space"), the same way.
    SetVoiceHotkey(String),
    /// The theme or language setting changed: restyle and re-word the open windows now (set the language with
    /// [`foxy_core::i18n::set`] first).
    Restyle,
    /// The first-run welcome window: name, model key (skippable), how to use Foxy. Answered with
    /// [`FaceEvent::Welcome`].
    ShowWelcome(Settings),
    /// The answer to [`FaceEvent::SignIn`]: the provider's new key, or why it failed. The window that asked puts
    /// the key in its (masked) key field and comes back to the front.
    SignedIn { id: u32, result: Result<Secret, String> },
    /// The answer to [`FaceEvent::FindLocal`]: ids of the local model servers that answered (e.g. "ollama").
    LocalServers(Vec<String>),
    /// The running task waits for the user (they are talking to Foxy): the header's fox shows "Paused".
    Paused(bool),
    /// The running task's phase (Thinking, Looking, Acting, waiting for you, …): the chat's state fox shows it.
    TaskStatus(foxy_core::TaskStatus),
    /// Where an interruptible task stands: held, paused ("▶ Resume"), taken over ("You took over · ▶ Give back"),
    /// the requests lined up ("Queued: … (1)" with ✕ and "Do now"), and a stopped task that can be resumed.
    /// Answered with [`FaceEvent::Resume`], [`FaceEvent::Unqueue`], [`FaceEvent::DoNow`].
    Control(foxy_core::ControlView),
    /// How Foxy works (the chat header's switch shows it).
    Mode(Mode),
    /// Offline speech models for Settings › Voice: the catalog, what is on this PC, and any download.
    VoiceModels(Vec<VoiceModelInfo>),
    /// Local Ollama models for Settings › Model (`None`: Ollama isn't running), and a pull's progress.
    Ollama(Option<OllamaInfo>),
    /// Restore cursors, remove the tray icon, close every window and end the UI thread.
    Quit,
}

/// How Foxy works, switched from the chat header (saved as FOXY_MODE).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// He asks before anything risky (the default).
    #[default]
    AskFirst,
    /// With his own pointer only: he never moves yours, and still asks before anything risky.
    Background,
    /// He drives your mouse and keyboard, and still asks before anything risky.
    Drive,
    /// He shows where to click and what to type, and never acts himself.
    Guide,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::AskFirst, Mode::Background, Mode::Drive, Mode::Guide];

    /// The FOXY_MODE value.
    pub fn code(self) -> &'static str {
        match self {
            Mode::AskFirst => "ask",
            Mode::Background => "background",
            Mode::Drive => "drive",
            Mode::Guide => "guide",
        }
    }

    /// A FOXY_MODE value (anything else is the default).
    pub fn from_code(s: Option<&str>) -> Mode {
        let s = s.unwrap_or_default().trim().to_ascii_lowercase();
        Mode::ALL.into_iter().find(|m| m.code() == s).unwrap_or_default()
    }
}

/// One offline speech model, as Settings › Voice lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceModelInfo {
    pub id: String,
    pub name: String,
    /// Language codes it understands.
    pub languages: Vec<String>,
    /// Download size in MB.
    pub mb: u64,
    /// 0 fastest, 1 fast, 2 slower.
    pub speed: u8,
    /// On this PC.
    pub downloaded: bool,
    /// Came with the installer (can't be deleted).
    pub bundled: bool,
    /// The one chosen in the settings (FOXY_VOICE_MODEL).
    pub chosen: bool,
    /// Being downloaded: percent done.
    pub progress: Option<u8>,
    /// Why the last download or delete failed.
    pub error: Option<String>,
}

/// Ollama's local models, for Settings › Model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OllamaInfo {
    /// Model names (`llama3.2:3b`…).
    pub models: Vec<String>,
    /// A pull in progress: (model, percent).
    pub pulling: Option<(String, u8)>,
    /// The last pull's error.
    pub error: Option<String>,
}

/// What the face tells the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaceEvent {
    /// The user sent a request from the popup.
    Submit(String),
    /// The user answered an approval card.
    Approval { id: u64, allow: bool },
    /// Tab in the input while a task runs: line this request up for when the task is over (Enter steers it).
    Queue(String),
    /// "▶ Resume" / "Give back": a paused or taken-over task goes on, or a stopped one starts again.
    Resume,
    /// ✕ on queued request `i` (oldest first).
    Unqueue(usize),
    /// "Do now" on queued request `i`: it replaces the running task (which can be resumed later).
    DoNow(usize),
    /// Stop button (popup or tray).
    StopRequested,
    /// The hotkey was tapped (the popup was toggled).
    HotkeyTap,
    /// The user asked for the settings (gear in the chat, tray menu, or typing "/settings").
    OpenSettings,
    /// The user pressed Save in the Settings window.
    SaveSettings(Settings),
    /// List the models at the endpoint in `settings` (typed values win over saved ones). Answered with
    /// [`FaceCmd::Models`] carrying the same `id`.
    ProbeModels { id: u32, settings: Settings },
    /// The welcome window finished: the user's name (already stored), and the model settings unless skipped.
    Welcome { name: String, settings: Option<Settings> },
    /// Sign in to `provider` (a [`foxy_core::providers`] id) through the browser. Answered with
    /// [`FaceCmd::SignedIn`] carrying the same `id`.
    SignIn { id: u32, provider: String },
    /// The user gave up on sign-in `id` (Cancel, closed the window): stop waiting for the browser.
    CancelSignIn(u32),
    /// Check which local model servers (Ollama, LM Studio) are running. Answered with [`FaceCmd::LocalServers`].
    FindLocal,
    /// Start listening: Foxy's hotkey or the voice shortcut is held, the voice shortcut was pressed, or the mic
    /// button was clicked. `hands_free`: the take ends by itself after a pause (see `foxy_voice::EndOfSpeech`).
    /// Ignored while a take is running.
    VoiceStart { hands_free: bool },
    /// The voice shortcut was only tapped: keep the running take going hands-free.
    VoiceHandsFree,
    /// Stop listening and send what was said (key released, tapped again, mic button clicked again).
    VoiceStop,
    /// Stop listening and drop the take (Esc, or the chat was closed).
    VoiceCancel,
    /// "New chat": forget the conversation (the chat is already cleared).
    NewChat,
    /// The user picked how Foxy works in the chat header.
    SetMode(Mode),
    /// Settings › Voice: download (true) or delete (false) offline speech model `id`.
    VoiceModel { id: String, download: bool },
    /// Settings › Voice: cancel the running model download.
    CancelVoiceModel,
    /// Settings › Model: pull this model with Ollama.
    OllamaPull(String),
    /// Settings › Model asks what Ollama has (answered with [`FaceCmd::Ollama`]).
    OllamaList,
    /// Esc in the chat: stop reading a reply aloud.
    StopSpeaking,
    /// The welcome window's "See it work first": a scripted demo that needs no key and acts on nothing.
    Demo,
    /// The face shut down (Quit command or tray Quit).
    Quit,
}

/// What the Settings window shows and saves. Saved API keys never travel to the face: the window only learns
/// whether one exists, and a key the user typed travels back once, in [`FaceEvent::SaveSettings`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// Chat endpoint: the Claude API or any OpenAI-compatible one (FOXY_BASE_URL). Its provider is found from it
    /// ([`foxy_core::providers::detect`]).
    pub base_url: String,
    /// Chat model (FOXY_MODEL).
    pub model: String,
    /// A chat key is saved (FOXY_API_KEY, GROQ_API_KEY or OPENAI_API_KEY).
    pub has_key: bool,
    /// A chat key typed in the window; `None` keeps the saved one.
    pub new_key: Option<String>,
    /// Providers (ids) that have a saved key, so switching back to one needs no new key. Only presence travels.
    pub keys: Vec<String>,
    /// Wire protocol (FOXY_API_STYLE): "chat", "responses", "anthropic", or "" to pick from the endpoint.
    pub api_style: String,
    /// Thinking effort "low" / "medium" / "high" (FOXY_REASONING); "" is the provider's default.
    pub effort: String,
    /// Fox size (FOXY_FOX_SIZE).
    pub fox_size: FoxSize,
    /// "system" / "dark" / "light" (FOXY_THEME).
    pub theme: String,
    /// Risky steps run without asking (FOXY_FULL_ACCESS=1).
    pub full_access: bool,
    /// Foxy has his own pointer and works next to the user (FOXY_SHARED_CURSOR, on unless "0").
    pub shared_cursor: bool,
    /// The global hotkey, e.g. "Ctrl+Alt+F" (FOXY_HOTKEY).
    pub hotkey: String,
    /// The voice shortcut, e.g. "Ctrl+Alt+Space" (FOXY_VOICE_HOTKEY).
    pub voice_hotkey: String,
    /// Saying "Foxy" starts listening (FOXY_WAKE_WORD).
    pub wake_word: bool,
    /// Interface language (FOXY_LANGUAGE): "auto" (the Windows display language) or an installer code such as
    /// "fr" or "zhtw" (see [`foxy_core::i18n::Lang`]). Settings previews a choice at once and reverts on Cancel.
    pub language: String,
    /// Short sounds for listening, sent, done, needs your OK and failed (FOXY_SOUNDS, on unless "0").
    pub sounds: bool,
    /// Their loudness, 0–100 (FOXY_SOUND_VOLUME).
    pub sound_volume: u8,
    /// The wake phrase ("Foxy", "Hey Foxy", or the user's own; FOXY_WAKE_PHRASE).
    pub wake_phrase: String,
    /// How readily it is heard, 0–100 (FOXY_WAKE_SENSITIVITY).
    pub wake_sensitivity: u8,
    /// Foxy reads his answers aloud with a Windows voice, offline (FOXY_SPEAK_REPLIES).
    pub speak_replies: bool,
    /// The offline speech model in use (FOXY_VOICE_MODEL; "" is the default).
    pub voice_model: String,
    /// How Foxy works (FOXY_MODE).
    pub mode: Mode,
    /// The provider whose data notice the user accepted (FOXY_DISCLOSED: the endpoint's host).
    pub disclosed: String,
}

impl std::fmt::Debug for Settings {
    // Hand-written so a typed key can never end up in a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let typed = |k: &Option<String>| if k.is_some() { "[typed]" } else { "-" };
        f.debug_struct("Settings")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("has_key", &self.has_key)
            .field("new_key", &typed(&self.new_key))
            .field("keys", &self.keys)
            .field("api_style", &self.api_style)
            .field("effort", &self.effort)
            .field("fox_size", &self.fox_size)
            .field("theme", &self.theme)
            .field("full_access", &self.full_access)
            .field("shared_cursor", &self.shared_cursor)
            .field("hotkey", &self.hotkey)
            .field("voice_hotkey", &self.voice_hotkey)
            .field("wake_word", &self.wake_word)
            .field("language", &self.language)
            .field("sounds", &self.sounds)
            .field("sound_volume", &self.sound_volume)
            .field("wake_phrase", &self.wake_phrase)
            .field("wake_sensitivity", &self.wake_sensitivity)
            .field("speak_replies", &self.speak_replies)
            .field("voice_model", &self.voice_model)
            .field("mode", &self.mode)
            .field("disclosed", &self.disclosed)
            .finish()
    }
}

/// A key on its way from a browser sign-in to the window. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

/// For demos and tests run from a background shell: never inject the Alt tap that unlocks the foreground (it
/// would reach the window the user is in). Foxy's windows may then open without the keyboard focus.
#[doc(hidden)]
pub fn no_input_injection() {
    win::NO_INJECT.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// A notice in Foxy's style (before his face is up), blocking until the user closes it: Foxy's own
/// `MessageBoxW`.
pub fn notice(text: &str) {
    notice::show(text);
}

/// Open a web page in the user's browser. Only `https://` pages (and `http://` on this PC) are opened.
pub fn open_url(url: &str) -> bool {
    win::open_url(url)
}

/// Models found at an endpoint (see [`FaceEvent::ProbeModels`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelList {
    /// The probe's id.
    pub id: u32,
    /// Chat model ids, best first; or a short error with no key in it.
    pub models: Result<Vec<String>, String>,
    /// Round trip in milliseconds.
    pub ms: u64,
}

/// What the microphone is doing (see [`FaceCmd::Mic`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mic {
    #[default]
    Off,
    /// Recording a take.
    Listening,
    /// The take is being turned into text (or the engine is being downloaded first).
    Transcribing,
}

/// The offline speech engine (see [`FaceCmd::VoiceEngine`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceEngine {
    /// Not reported yet.
    #[default]
    Unknown,
    /// On this PC and ready.
    Ready,
    /// Downloaded once, the first time the user talks: `mb` megabytes.
    NotDownloaded { mb: u64 },
    /// Being downloaded now.
    Downloading { percent: u8 },
}

/// The microphone level now (0..1 RMS, as `foxy_voice::Meter::level` reads it), for the mic button's level ring.
/// Callable from any thread; set it a few times a second while listening.
pub fn set_mic_level(level: f32) {
    popup::set_level(level);
}

/// The chat (quick bar or full chat) is on screen, so a voice take shows there; otherwise Foxy listens from the
/// screen edge and his bubble answers. Callable from any thread.
pub fn chat_open() -> bool {
    popup::chat_open()
}

struct Inner {
    tx: Sender<FaceCmd>,
    hwnd: isize,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    fn post(&self) {
        // SAFETY: posting to a window owned by the UI thread; if it is gone the call just fails.
        let _ = unsafe {
            PostMessageW(Some(HWND(self.hwnd as *mut _)), ui::WM_FACE_CMD, WPARAM(0), LPARAM(0))
        };
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Last handle gone: shut the UI down and make sure the user's cursor is back.
        let running = self.thread.lock().ok().is_some_and(|t| t.as_ref().is_some_and(|h| !h.is_finished()));
        if running {
            let _ = self.tx.send(FaceCmd::Quit);
            self.post();
        }
        if cursor::skin_on() {
            restore_system_cursors();
        }
    }
}

/// Handle to the face's UI thread. Cheap to clone; `Send + Sync`.
#[derive(Clone)]
pub struct Face {
    inner: Arc<Inner>,
}

impl Face {
    /// Spawn the UI thread and create every window (hidden). Events arrive on `events`.
    pub fn start(events: Sender<FaceEvent>) -> anyhow::Result<Face> {
        // Crash recovery: an older version may have died with the orange cursor applied (once per install).
        cursor::reload_legacy_cursor_scheme_once();
        assets::warm_up();
        // Guide mode's marks (points, circles, arrows, strokes): a thread that sleeps until there is one.
        ink::start();
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("foxy-face".into())
            .spawn(move || ui::run(rx, events, ready_tx))?;
        let hwnd = match ready_rx.recv() {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => anyhow::bail!("foxy-face: UI setup failed: {e}"),
            Err(_) => anyhow::bail!("foxy-face: UI thread exited during setup"),
        };
        Ok(Face { inner: Arc::new(Inner { tx, hwnd, thread: Mutex::new(Some(thread)) }) })
    }

    /// The global hotkey registered right now (the user's FOXY_HOTKEY, else "Win+Shift+F", else "Ctrl+Alt+F"),
    /// or "" if none. Follows changes made in Settings.
    pub fn hotkey(&self) -> String {
        hotkey::current_label(hotkey::Which::Main)
    }

    /// The voice shortcut registered right now (the user's FOXY_VOICE_HOTKEY, else "Ctrl+Alt+Space", else
    /// "Ctrl+Alt+V"), or "" if none.
    pub fn voice_hotkey(&self) -> String {
        hotkey::current_label(hotkey::Which::Voice)
    }

    /// Queue a command for the UI thread (never blocks).
    pub fn send(&self, cmd: FaceCmd) {
        if self.inner.tx.send(cmd).is_ok() {
            self.inner.post();
        }
    }

    /// Wait for the UI thread to exit (after [`FaceCmd::Quit`] or the tray's Quit).
    pub fn join(self) {
        let handle = self.inner.thread.lock().ok().and_then(|mut t| t.take());
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_debug_hides_typed_keys() {
        let s = Settings { new_key: Some("sk-secret".into()), ..Default::default() };
        let d = format!("{s:?}");
        assert!(!d.contains("secret"), "{d}");
        assert!(d.contains("[typed]"));
        let cmd = FaceCmd::SignedIn { id: 1, result: Ok(Secret("sk-or-v1-secret".into())) };
        assert!(!format!("{cmd:?}").contains("sk-or-v1"));
    }

    #[test]
    fn face_is_send_sync_clone() {
        fn check<T: Send + Sync + Clone>() {}
        check::<Face>();
    }
}
