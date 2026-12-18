//! The state of a task the user can interrupt: whether it may act now, what the user said meanwhile, and the
//! requests lined up behind it.
//!
//! - **Running**: the task acts freely.
//! - **Holding** (soft): the user started talking (the wake word, the hotkey, the mic button, or plain speech). The
//!   model call in flight goes on and its answer waits, but no new action runs until the words are in (or the
//!   hold lapses: [`HOLD_MAX`], or [`FALSE_WAKE`] after a wake word with nothing said).
//! - **Paused** (hard): "wait", or the user took over with a click. Nothing runs until "continue" (or Give back).
//!   No timeout; one reminder after [`REMIND_AFTER`].
//! - **Awaiting**: an approval card or a question is up; what the user says is first the answer to it.
//! - **Stopping**: Stop, "stop", or a replacement: the task is being cancelled. It stays resumable for
//!   [`RESUMABLE_FOR`], and a replacement starts once it is over.
//!
//! The rules are pure ([`State`], with the time passed in) so every transition is tested; [`Control`] wraps them
//! for threads and mirrors the gate in atomics, so the agent checks it before each action at no cost.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{Awaiting, Intent, Side, Verdict};

/// A soft hold with no words lapses after this long.
pub const HOLD_MAX: Duration = Duration::from_secs(8);
/// After a wake word, this much quiet releases the hold (a false wake).
pub const FALSE_WAKE: Duration = Duration::from_millis(1200);
/// A pause reminds the user once after this long.
pub const REMIND_AFTER: Duration = Duration::from_secs(600);
/// A stopped task can be resumed ("continue") for this long.
pub const RESUMABLE_FOR: Duration = Duration::from_secs(600);
/// An approval said aloud counts only for a take that started this long after the card showed.
pub const CARD_GUARD: Duration = Duration::from_millis(600);

/// What started a soft hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldBy {
    /// The wake word.
    Wake,
    /// The hotkey, the voice shortcut or the mic button.
    Hotkey,
    /// Plain speech (no wake word): only the next action waits.
    Speech,
}

/// Why the task is paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseBy {
    /// "Wait", "attends".
    User,
    /// The user clicked while Foxy worked next to them (shared cursor): he hands the PC back.
    TookOver,
}

/// Where the words came from, which decides whether a "yes" may answer an approval card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Typed in the chat.
    Typed,
    /// A take started by the wake word, `at` when it started.
    Wake { at: Instant },
    /// A take started by the hotkey or the mic button.
    Hotkey { at: Instant },
    /// A take started by plain speech (never trusted with a yes).
    Speech,
}

/// What the task may do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Go,
    /// Soft: the next action waits for the user's words.
    Hold,
    /// Hard: nothing until "continue".
    Pause,
}

/// What the app should do after a transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Cancel the task now: abort the model call, release the input, withdraw cards and questions.
    Abort,
    /// Words reached the running task (a model call in flight is asked again with them).
    Steered,
    /// Start this request now (a queued one, a replacement, a resumed task).
    Start(String),
    /// Answer the approval card.
    Approve(bool),
    /// The answer to Foxy's question.
    Answer(String),
    /// A side question to answer (locally or with a light model call); the task goes on.
    SideAnswer(Side, String),
    /// The user took the PC back over, then gave it back: the take-over watch goes on.
    GiveBack,
    /// Something to tell the user.
    Note(Note),
}

/// What Foxy tells the user about a transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    Paused,
    Resumed,
    /// "Queued: …" with the queue's length.
    Queued(String, usize),
    Stopped,
    Replacing(String),
    TookOver,
    /// The pause has lasted a long time.
    Remind,
    /// The task was stopped with requests lined up: start the next one?
    StartQueued(String),
    /// A "yes" that can't answer the card (plain speech, or said before the card was readable).
    YesIgnored,
}

/// The phase as the face shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Running,
    Holding,
    Paused,
    TookOver,
    Awaiting,
    Stopping,
}

/// What the face shows of the state: the phase, the queue, and whether a stopped task can be resumed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub phase: Phase,
    pub queue: Vec<String>,
    /// A stopped task can be resumed ("continue", the Resume chip).
    pub resumable: Option<String>,
}

/// The pure state. Every method takes `now`.
#[derive(Debug, Default)]
pub struct State {
    running: bool,
    goal: String,
    hold: Option<(HoldBy, Instant)>,
    pause: Option<(PauseBy, Instant, bool)>,
    awaiting: Awaiting,
    card_since: Option<Instant>,
    stopping: bool,
    steers: VecDeque<String>,
    queue: VecDeque<String>,
    resumable: Option<(String, Instant)>,
    /// Starts once the task being stopped is over (a replacement, "Do now").
    after_stop: Option<String>,
    /// Foxy asked "start the queued one?" after a stop.
    offered: bool,
}

/// What resuming a stopped task asks for.
pub fn resume_request(goal: &str) -> String {
    format!("{goal}\n\n(Continue this request where it stopped; check the screen first, some of it may already be done.)")
}

impl State {
    pub fn gate(&self) -> Gate {
        if self.pause.is_some() {
            Gate::Pause
        } else if self.hold.is_some() {
            Gate::Hold
        } else {
            Gate::Go
        }
    }

    pub fn running(&self) -> bool {
        self.running
    }

    pub fn awaiting(&self) -> Awaiting {
        self.awaiting
    }

    pub fn goal(&self) -> &str {
        &self.goal
    }

    pub fn view(&self, now: Instant) -> View {
        let phase = match () {
            _ if self.stopping => Phase::Stopping,
            _ if !self.running => Phase::Idle,
            _ if self.awaiting != Awaiting::Nothing => Phase::Awaiting,
            _ => match (self.pause, self.hold) {
                (Some((PauseBy::TookOver, ..)), _) => Phase::TookOver,
                (Some(_), _) => Phase::Paused,
                (None, Some(_)) => Phase::Holding,
                (None, None) => Phase::Running,
            },
        };
        let resumable = self.resumable.as_ref().filter(|(_, at)| now.duration_since(*at) < RESUMABLE_FOR).map(|(g, _)| g.clone());
        View { phase, queue: self.queue.iter().cloned().collect(), resumable: resumable.filter(|_| !self.running) }
    }

    /// A task starts.
    pub fn start(&mut self, goal: &str) {
        self.running = true;
        self.goal = goal.to_string();
        self.hold = None;
        self.pause = None;
        self.awaiting = Awaiting::Nothing;
        self.card_since = None;
        self.stopping = false;
        self.steers.clear();
        self.after_stop = None;
        self.offered = false;
        self.resumable = None;
    }

    /// The task ended (`stopped`: by the user, a takeover or a replacement). What starts next, if anything.
    pub fn finish(&mut self, stopped: bool, now: Instant) -> Vec<Effect> {
        let was_stopping = std::mem::take(&mut self.stopping);
        self.running = false;
        self.hold = None;
        self.pause = None;
        self.awaiting = Awaiting::Nothing;
        self.steers.clear();
        if let Some(next) = self.after_stop.take() {
            return vec![Effect::Start(next)];
        }
        if stopped || was_stopping {
            self.resumable = Some((std::mem::take(&mut self.goal), now));
            if let Some(next) = self.queue.front() {
                self.offered = true;
                return vec![Effect::Note(Note::StartQueued(next.clone()))];
            }
            return Vec::new();
        }
        self.queue.pop_front().map(Effect::Start).into_iter().collect()
    }

    /// The user starts talking (soft hold). False when nothing changed (no task, already holding or paused).
    pub fn hold(&mut self, by: HoldBy, now: Instant) -> bool {
        if !self.running || self.stopping || self.pause.is_some() || self.awaiting != Awaiting::Nothing {
            return false;
        }
        match self.hold {
            // A stronger reason takes over (plain speech, then "Foxy").
            Some((HoldBy::Speech, _)) if by != HoldBy::Speech => {
                self.hold = Some((by, now));
                true
            }
            Some(_) => false,
            None => {
                self.hold = Some((by, now));
                true
            }
        }
    }

    /// The soft hold ends without words (nothing was said, noise). `by`: only a hold started that way.
    pub fn release(&mut self, by: Option<HoldBy>) -> bool {
        match self.hold {
            Some((h, _)) if by.is_none_or(|b| b == h) => {
                self.hold = None;
                true
            }
            _ => false,
        }
    }

    /// An approval card (or a question) comes up, or goes.
    pub fn set_awaiting(&mut self, a: Awaiting, now: Instant) {
        self.awaiting = a;
        self.card_since = (a == Awaiting::Approval).then_some(now);
        if a != Awaiting::Nothing {
            self.hold = None;
        }
    }

    /// A "yes" from `source` may answer the card: typed, or a take the user started on purpose after the card
    /// was readable. Plain speech (or Foxy's own voice) never says yes.
    fn trusted_yes(&self, source: Source) -> bool {
        let since = self.card_since.map(|c| c + CARD_GUARD);
        match source {
            Source::Typed => true,
            Source::Wake { at } | Source::Hotkey { at } => since.is_none_or(|s| at >= s),
            Source::Speech => false,
        }
    }

    fn stop(&mut self) -> Vec<Effect> {
        if !self.running {
            return Vec::new();
        }
        self.stopping = true;
        self.hold = None;
        self.pause = None;
        self.steers.clear();
        vec![Effect::Abort, Effect::Note(Note::Stopped)]
    }

    fn resume(&mut self) -> Vec<Effect> {
        self.hold = None;
        match self.pause.take() {
            Some((PauseBy::TookOver, ..)) => vec![Effect::GiveBack, Effect::Note(Note::Resumed)],
            Some(_) => vec![Effect::Note(Note::Resumed)],
            None => Vec::new(),
        }
    }

    /// The user's words, classified. Empty: not about the task (an idle request goes its usual way).
    pub fn heard(&mut self, v: &Verdict, source: Source, now: Instant) -> Vec<Effect> {
        if !self.running {
            return self.heard_idle(v);
        }
        if self.stopping {
            // Being cancelled: a new request waits for it to end.
            return match v.intent {
                Intent::Noise | Intent::Stop | Intent::Pause | Intent::Resume | Intent::Yes | Intent::No => Vec::new(),
                _ => {
                    self.after_stop = Some(v.text.clone());
                    vec![Effect::Note(Note::Replacing(v.text.clone()))]
                }
            };
        }
        match (self.awaiting, v.intent) {
            (Awaiting::Approval, Intent::Yes) if self.trusted_yes(source) => return self.answered(vec![Effect::Approve(true)]),
            (Awaiting::Approval, Intent::Yes) => {
                self.hold = None;
                return vec![Effect::Note(Note::YesIgnored)];
            }
            (Awaiting::Approval, Intent::No) => return self.answered(vec![Effect::Approve(false)]),
            (Awaiting::Approval, Intent::Stop) => {
                let mut out = self.answered(vec![Effect::Approve(false)]);
                out.extend(self.stop());
                return out;
            }
            // Anything else while the card is up: deny it, and the task hears the words before acting again.
            (Awaiting::Approval, Intent::Steer | Intent::Replace) => {
                let mut out = self.answered(vec![Effect::Approve(false)]);
                out.extend(self.heard(v, source, now));
                return out;
            }
            (Awaiting::Question, Intent::Stop) => {
                self.awaiting = Awaiting::Nothing;
                return self.stop();
            }
            (Awaiting::Question, Intent::Pause) => {}
            (Awaiting::Question, _) => return self.answered(vec![Effect::Answer(v.text.clone())]),
            _ => {}
        }
        match v.intent {
            Intent::Stop => self.stop(),
            Intent::Pause => {
                self.hold = None;
                if self.pause.is_none() {
                    self.pause = Some((PauseBy::User, now, false));
                }
                vec![Effect::Note(Note::Paused)]
            }
            Intent::Resume => self.resume(),
            Intent::Steer | Intent::Answer => {
                self.steers.push_back(v.text.clone());
                // Words after "wait" are what the user waited for: go on with them.
                let mut out = if matches!(self.pause, Some((PauseBy::User, ..))) { self.resume() } else { Vec::new() };
                self.hold = None;
                out.insert(0, Effect::Steered);
                out
            }
            Intent::Queue => {
                self.hold = None;
                self.queue.push_back(v.text.clone());
                vec![Effect::Note(Note::Queued(v.text.clone(), self.queue.len()))]
            }
            Intent::Replace => {
                self.after_stop = Some(v.text.clone());
                let mut out = self.stop();
                out.retain(|e| *e != Effect::Note(Note::Stopped));
                out.push(Effect::Note(Note::Replacing(v.text.clone())));
                out
            }
            Intent::Side(s) => {
                self.hold = None;
                vec![Effect::SideAnswer(s, v.text.clone())]
            }
            Intent::Noise | Intent::Yes | Intent::No => {
                self.hold = None;
                Vec::new()
            }
        }
    }

    fn answered(&mut self, out: Vec<Effect>) -> Vec<Effect> {
        self.awaiting = Awaiting::Nothing;
        self.card_since = None;
        self.hold = None;
        out
    }

    fn heard_idle(&mut self, v: &Verdict) -> Vec<Effect> {
        match v.intent {
            Intent::Resume | Intent::Yes if self.offered && !self.queue.is_empty() => {
                self.offered = false;
                self.queue.pop_front().map(Effect::Start).into_iter().collect()
            }
            Intent::Resume => match self.resumable.take() {
                Some((goal, _)) => vec![Effect::Start(resume_request(&goal))],
                None => Vec::new(),
            },
            _ => {
                self.offered = false;
                Vec::new()
            }
        }
    }

    /// The Stop button, the tray, Esc.
    pub fn stop_pressed(&mut self) -> Vec<Effect> {
        self.stop()
    }

    /// The user clicked while Foxy worked next to them: he pauses and hands the PC back.
    pub fn took_over(&mut self, now: Instant) -> Vec<Effect> {
        if !self.running || self.stopping || matches!(self.pause, Some((PauseBy::TookOver, ..))) {
            return Vec::new();
        }
        self.hold = None;
        self.pause = Some((PauseBy::TookOver, now, false));
        vec![Effect::Note(Note::TookOver)]
    }

    /// Give back / Resume chip.
    pub fn give_back(&mut self) -> Vec<Effect> {
        if self.running { self.resume() } else { self.heard_idle(&Verdict::new(Intent::Resume, "", true)) }
    }

    /// The ✕ on a queued request.
    pub fn unqueue(&mut self, i: usize) -> bool {
        self.queue.remove(i).is_some()
    }

    /// "Do now" on a queued request: it replaces the running task (which stays resumable), or starts at once.
    pub fn do_now(&mut self, i: usize) -> Vec<Effect> {
        let Some(next) = self.queue.remove(i) else { return Vec::new() };
        if !self.running {
            return vec![Effect::Start(next)];
        }
        self.heard(&Verdict::new(Intent::Replace, next, true), Source::Typed, Instant::now())
    }

    /// Time passes: a soft hold with no words lapses, a long pause reminds once, a stopped task stops being
    /// resumable. `talking`: a take is recording or being transcribed now (the hold is still in use).
    pub fn tick(&mut self, now: Instant, talking: bool) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some((by, since)) = self.hold {
            let quiet = now.duration_since(since);
            if !talking && (quiet >= HOLD_MAX || by == HoldBy::Wake && quiet >= FALSE_WAKE) || quiet >= HOLD_MAX * 8 {
                self.hold = None;
            }
        }
        if let Some((by, since, false)) = self.pause
            && now.duration_since(since) >= REMIND_AFTER
        {
            self.pause = Some((by, since, true));
            out.push(Effect::Note(Note::Remind));
        }
        if self.resumable.as_ref().is_some_and(|(_, at)| now.duration_since(*at) >= RESUMABLE_FOR) {
            self.resumable = None;
        }
        out
    }

    /// The next thing the user said for the task to take into account.
    pub fn take_steer(&mut self) -> Option<String> {
        self.steers.pop_front()
    }

    pub fn steer_pending(&self) -> bool {
        !self.steers.is_empty()
    }
}

/// [`State`] shared between threads, with the gate mirrored in atomics for the agent's checks.
#[derive(Default)]
pub struct Control {
    state: Mutex<State>,
    gate: AtomicU8,
    steer: AtomicBool,
}

impl Control {
    pub fn new() -> Control {
        Control::default()
    }

    /// Run `f` on the state, then refresh the mirrors.
    pub fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let out = f(&mut s);
        self.gate.store(
            match s.gate() {
                Gate::Go => 0,
                Gate::Hold => 1,
                Gate::Pause => 2,
            },
            Ordering::SeqCst,
        );
        self.steer.store(s.steer_pending(), Ordering::SeqCst);
        out
    }

    /// What the task may do now (lock-free).
    pub fn gate(&self) -> Gate {
        match self.gate.load(Ordering::SeqCst) {
            0 => Gate::Go,
            1 => Gate::Hold,
            _ => Gate::Pause,
        }
    }

    /// Words wait for the task (lock-free).
    pub fn steer_pending(&self) -> bool {
        self.steer.load(Ordering::SeqCst)
    }

    pub fn take_steer(&self) -> Option<String> {
        if !self.steer_pending() {
            return None;
        }
        self.with(State::take_steer)
    }

    pub fn view(&self) -> View {
        self.with(|s| s.view(Instant::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(intent: Intent, text: &str) -> Verdict {
        Verdict::new(intent, text, true)
    }

    fn running() -> (State, Instant) {
        let mut s = State::default();
        s.start("write an email to Sarah");
        (s, Instant::now())
    }

    #[test]
    fn a_hold_blocks_the_next_action_and_words_release_it() {
        let (mut s, t) = running();
        assert_eq!(s.gate(), Gate::Go);
        assert!(s.hold(HoldBy::Speech, t));
        assert_eq!(s.gate(), Gate::Hold);
        assert!(!s.hold(HoldBy::Speech, t), "already holding");
        assert!(s.hold(HoldBy::Wake, t), "the wake word takes over a speech hold");
        assert!(s.heard(&v(Intent::Noise, "mm"), Source::Speech, t).is_empty());
        assert_eq!(s.gate(), Gate::Go, "noise releases at once");
    }

    #[test]
    fn holds_lapse_but_pauses_never_do() {
        let (mut s, t) = running();
        s.hold(HoldBy::Speech, t);
        s.tick(t + HOLD_MAX - Duration::from_millis(1), false);
        assert_eq!(s.gate(), Gate::Hold);
        s.tick(t + HOLD_MAX, false);
        assert_eq!(s.gate(), Gate::Go, "no words in 8 s");
        s.hold(HoldBy::Wake, t);
        s.tick(t + FALSE_WAKE, true);
        assert_eq!(s.gate(), Gate::Hold, "the take still listens");
        s.tick(t + FALSE_WAKE, false);
        assert_eq!(s.gate(), Gate::Go, "a false wake: released after 1.2 s of quiet");
        s.heard(&v(Intent::Pause, "wait"), Source::Typed, t);
        assert_eq!(s.gate(), Gate::Pause);
        assert!(s.tick(t + Duration::from_secs(300), false).is_empty());
        assert_eq!(s.tick(t + REMIND_AFTER, false), vec![Effect::Note(Note::Remind)]);
        assert!(s.tick(t + REMIND_AFTER * 3, false).is_empty(), "one reminder");
        assert_eq!(s.gate(), Gate::Pause, "never resumes by itself");
        assert_eq!(s.heard(&v(Intent::Resume, "continue"), Source::Typed, t), vec![Effect::Note(Note::Resumed)]);
        assert_eq!(s.gate(), Gate::Go);
    }

    #[test]
    fn a_hold_never_starts_when_there_is_nothing_to_hold() {
        let mut s = State::default();
        let t = Instant::now();
        assert!(!s.hold(HoldBy::Wake, t), "idle");
        s.start("x");
        s.heard(&v(Intent::Pause, "wait"), Source::Typed, t);
        assert!(!s.hold(HoldBy::Speech, t), "paused already");
        s.heard(&v(Intent::Resume, "go on"), Source::Typed, t);
        s.set_awaiting(Awaiting::Approval, t);
        assert!(!s.hold(HoldBy::Speech, t), "the card is up: speech is the answer");
    }

    #[test]
    fn stop_aborts_keeps_it_resumable_and_offers_the_queue() {
        let (mut s, t) = running();
        s.heard(&v(Intent::Queue, "open Spotify"), Source::Typed, t);
        assert_eq!(s.heard(&v(Intent::Stop, "stop"), Source::Speech, t), vec![Effect::Abort, Effect::Note(Note::Stopped)]);
        assert_eq!(s.view(t).phase, Phase::Stopping);
        assert!(s.heard(&v(Intent::Stop, "stop"), Source::Speech, t).is_empty(), "already stopping");
        assert_eq!(s.finish(true, t), vec![Effect::Note(Note::StartQueued("open Spotify".into()))]);
        assert_eq!(s.view(t).resumable.as_deref(), Some("write an email to Sarah"));
        assert_eq!(s.heard(&v(Intent::Yes, "yes"), Source::Typed, t), vec![Effect::Start("open Spotify".into())], "the queue survives a stop");
        assert_eq!(s.heard(&v(Intent::Resume, "continue"), Source::Typed, t), vec![Effect::Start(resume_request("write an email to Sarah"))]);
        assert!(s.heard(&v(Intent::Resume, "continue"), Source::Typed, t).is_empty(), "resumed once");
    }

    #[test]
    fn resuming_a_stopped_task_has_a_time_limit() {
        let (mut s, t) = running();
        s.stop_pressed();
        s.finish(true, t);
        s.tick(t + RESUMABLE_FOR, false);
        assert_eq!(s.view(t + RESUMABLE_FOR).resumable, None);
        assert!(s.heard(&v(Intent::Resume, "continue"), Source::Typed, t).is_empty(), "a plain request then");
    }

    #[test]
    fn the_queue_runs_after_a_task_that_finished() {
        let (mut s, t) = running();
        assert_eq!(s.heard(&v(Intent::Queue, "open Spotify"), Source::Typed, t), vec![Effect::Note(Note::Queued("open Spotify".into(), 1))]);
        s.heard(&v(Intent::Queue, "check the weather"), Source::Typed, t);
        assert_eq!(s.view(t).queue.len(), 2);
        assert_eq!(s.finish(false, t), vec![Effect::Start("open Spotify".into())]);
        s.start("open Spotify");
        assert_eq!(s.finish(false, t), vec![Effect::Start("check the weather".into())]);
        s.start("check the weather");
        assert!(s.finish(false, t).is_empty());
    }

    #[test]
    fn queued_requests_can_be_dropped_or_done_now() {
        let (mut s, t) = running();
        s.heard(&v(Intent::Queue, "a"), Source::Typed, t);
        s.heard(&v(Intent::Queue, "b"), Source::Typed, t);
        assert!(s.unqueue(0) && !s.unqueue(5));
        assert_eq!(s.do_now(0), vec![Effect::Abort, Effect::Note(Note::Replacing("b".into()))]);
        assert_eq!(s.finish(true, t), vec![Effect::Start("b".into())]);
        assert!(s.view(t).queue.is_empty());
        s.heard(&v(Intent::Resume, "x"), Source::Typed, t);
    }

    #[test]
    fn replace_stops_then_starts_the_new_request() {
        let (mut s, t) = running();
        let out = s.heard(&v(Intent::Replace, "open Spotify"), Source::Typed, t);
        assert_eq!(out, vec![Effect::Abort, Effect::Note(Note::Replacing("open Spotify".into()))]);
        assert_eq!(s.finish(true, t), vec![Effect::Start("open Spotify".into())]);
        // A request arriving while a stop is under way also waits for it.
        let (mut s, t) = running();
        s.stop_pressed();
        assert_eq!(s.heard(&v(Intent::Queue, "open Excel"), Source::Typed, t), vec![Effect::Note(Note::Replacing("open Excel".into()))]);
        assert_eq!(s.finish(true, t), vec![Effect::Start("open Excel".into())]);
    }

    #[test]
    fn steers_reach_the_task_and_end_a_pause() {
        let (mut s, t) = running();
        assert_eq!(s.heard(&v(Intent::Steer, "make it shorter"), Source::Speech, t), vec![Effect::Steered]);
        assert!(s.steer_pending());
        s.heard(&v(Intent::Pause, "wait"), Source::Typed, t);
        assert_eq!(s.heard(&v(Intent::Steer, "use Gmail"), Source::Typed, t), vec![Effect::Steered, Effect::Note(Note::Resumed)]);
        assert_eq!(s.gate(), Gate::Go);
        assert_eq!(s.take_steer().as_deref(), Some("make it shorter"));
        assert_eq!(s.take_steer().as_deref(), Some("use Gmail"));
        assert_eq!(s.take_steer(), None);
    }

    #[test]
    fn side_questions_never_hold_the_task() {
        let (mut s, t) = running();
        s.hold(HoldBy::Wake, t);
        assert_eq!(s.heard(&v(Intent::Side(Side::Time), "what time is it"), Source::Wake { at: t }, t), vec![Effect::SideAnswer(Side::Time, "what time is it".into())]);
        assert_eq!(s.gate(), Gate::Go);
    }

    #[test]
    fn approvals_by_voice_need_a_deliberate_take_after_the_card() {
        let (mut s, t) = running();
        s.set_awaiting(Awaiting::Approval, t);
        let early = Source::Wake { at: t + Duration::from_millis(100) };
        assert_eq!(s.heard(&v(Intent::Yes, "yes"), early, t), vec![Effect::Note(Note::YesIgnored)], "said before the card was readable");
        assert_eq!(s.heard(&v(Intent::Yes, "yes"), Source::Speech, t), vec![Effect::Note(Note::YesIgnored)], "plain speech or Foxy's own voice");
        assert_eq!(s.awaiting(), Awaiting::Approval, "the card stays up");
        let late = Source::Hotkey { at: t + CARD_GUARD };
        assert_eq!(s.heard(&v(Intent::Yes, "yes"), late, t), vec![Effect::Approve(true)]);
        assert_eq!(s.awaiting(), Awaiting::Nothing);
        s.set_awaiting(Awaiting::Approval, t);
        assert_eq!(s.heard(&v(Intent::No, "no"), Source::Speech, t), vec![Effect::Approve(false)], "no always counts");
        s.set_awaiting(Awaiting::Approval, t);
        assert_eq!(s.heard(&v(Intent::Yes, "yes"), Source::Typed, t), vec![Effect::Approve(true)], "typed counts");
        s.set_awaiting(Awaiting::Approval, t);
        assert_eq!(s.heard(&v(Intent::Stop, "stop"), Source::Speech, t), vec![Effect::Approve(false), Effect::Abort, Effect::Note(Note::Stopped)]);
    }

    #[test]
    fn a_steer_while_the_card_is_up_denies_it_first() {
        let (mut s, t) = running();
        s.set_awaiting(Awaiting::Approval, t);
        assert_eq!(s.heard(&v(Intent::Steer, "no, the other file"), Source::Typed, t), vec![Effect::Approve(false), Effect::Steered]);
        assert!(s.steer_pending());
    }

    #[test]
    fn a_pending_question_takes_the_words_as_its_answer() {
        let (mut s, t) = running();
        s.set_awaiting(Awaiting::Question, t);
        assert_eq!(s.heard(&v(Intent::Answer, "the blue one"), Source::Speech, t), vec![Effect::Answer("the blue one".into())]);
        s.set_awaiting(Awaiting::Question, t);
        assert_eq!(s.heard(&v(Intent::Steer, "use Gmail"), Source::Typed, t), vec![Effect::Answer("use Gmail".into())]);
        s.set_awaiting(Awaiting::Question, t);
        assert_eq!(s.heard(&v(Intent::Pause, "wait"), Source::Typed, t), vec![Effect::Note(Note::Paused)]);
        assert_eq!(s.awaiting(), Awaiting::Question, "a pause keeps the question");
        s.set_awaiting(Awaiting::Question, t);
        assert_eq!(s.heard(&v(Intent::Stop, "stop"), Source::Typed, t), vec![Effect::Abort, Effect::Note(Note::Stopped)]);
    }

    #[test]
    fn a_takeover_pauses_and_give_back_resumes() {
        let (mut s, t) = running();
        assert_eq!(s.took_over(t), vec![Effect::Note(Note::TookOver)]);
        assert_eq!(s.view(t).phase, Phase::TookOver);
        assert_eq!(s.gate(), Gate::Pause);
        assert!(s.took_over(t).is_empty(), "once");
        assert_eq!(s.give_back(), vec![Effect::GiveBack, Effect::Note(Note::Resumed)]);
        assert_eq!(s.gate(), Gate::Go);
        // "continue" said aloud gives it back as well.
        s.took_over(t);
        assert_eq!(s.heard(&v(Intent::Resume, "continue"), Source::Speech, t), vec![Effect::GiveBack, Effect::Note(Note::Resumed)]);
    }

    #[test]
    fn the_view_follows_every_phase() {
        let mut s = State::default();
        let t = Instant::now();
        assert_eq!(s.view(t).phase, Phase::Idle);
        s.start("x");
        assert_eq!(s.view(t).phase, Phase::Running);
        s.hold(HoldBy::Hotkey, t);
        assert_eq!(s.view(t).phase, Phase::Holding);
        s.heard(&v(Intent::Pause, "wait"), Source::Typed, t);
        assert_eq!(s.view(t).phase, Phase::Paused);
        s.heard(&v(Intent::Resume, "go"), Source::Typed, t);
        s.set_awaiting(Awaiting::Question, t);
        assert_eq!(s.view(t).phase, Phase::Awaiting);
        s.set_awaiting(Awaiting::Nothing, t);
        s.stop_pressed();
        assert_eq!(s.view(t).phase, Phase::Stopping);
        s.finish(true, t);
        assert_eq!(s.view(t).phase, Phase::Idle);
    }

    #[test]
    fn idle_words_go_their_usual_way() {
        let mut s = State::default();
        let t = Instant::now();
        for i in [Intent::Steer, Intent::Queue, Intent::Side(Side::Time), Intent::Stop, Intent::Pause, Intent::Noise, Intent::Resume] {
            assert!(s.heard(&v(i, "x"), Source::Typed, t).is_empty(), "{i:?}");
        }
    }

    #[test]
    fn the_shared_control_mirrors_the_gate() {
        let c = Control::new();
        c.with(|s| s.start("x"));
        assert_eq!(c.gate(), Gate::Go);
        c.with(|s| s.hold(HoldBy::Speech, Instant::now()));
        assert_eq!(c.gate(), Gate::Hold);
        c.with(|s| s.heard(&v(Intent::Steer, "also y"), Source::Typed, Instant::now()));
        assert_eq!(c.gate(), Gate::Go);
        assert!(c.steer_pending());
        assert_eq!(c.take_steer().as_deref(), Some("also y"));
        assert!(!c.steer_pending());
        c.with(|s| s.heard(&v(Intent::Pause, "wait"), Source::Typed, Instant::now()));
        assert_eq!(c.gate(), Gate::Pause);
    }
}
