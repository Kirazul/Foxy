//! The app's side of interruptions: what the user said or typed to a running task goes through the classifier
//! ([`foxy_brain::interrupt::classify`]) into the state ([`foxy_brain::interrupt::control`]), and the effects
//! happen here: stop the task at once, tell it what the user said, line a request up, start the next one,
//! answer an approval card or a side question, hand the PC back after a takeover. A ticker lets soft holds lapse,
//! reminds about a long pause, notices a takeover click, and brings back a spoken reply turned down for nothing.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use foxy_brain::Client;
use foxy_brain::interrupt::control::{Effect, HoldBy, Note, Source, View};
use foxy_brain::interrupt::{self, Ctx, Intent, Side, Verdict};
use foxy_core::i18n::{Msg, t, tf};
use foxy_core::{ControlPhase, Pose, TaskStatus};
use foxy_face::sound::{self, Cue};
use foxy_face::{Face, FaceCmd};
use foxy_guard::Takeover;

use super::Shared;
use crate::config;

/// The longest the model may take to sort an unclear interjection (the task holds meanwhile).
const ASK_MODEL_MAX: Duration = Duration::from_millis(2500);
/// A spoken reply turned down because the user started talking comes back if no words follow in this long.
const DUCK_MAX: Duration = Duration::from_secs(2);
/// How often the ticker looks.
const TICK: Duration = Duration::from_millis(25);

/// What the running task has done so far, for side questions ("what are you doing?", "how long left?").
#[derive(Default)]
pub struct Progress {
    lines: VecDeque<String>,
    status: Option<TaskStatus>,
    step: u32,
}

impl Progress {
    pub fn said(&mut self, text: &str) {
        if self.lines.len() == 12 {
            self.lines.pop_front();
        }
        self.lines.push_back(text.to_string());
    }

    pub fn status(&mut self, s: &TaskStatus) {
        if let TaskStatus::Thinking { step } | TaskStatus::Reasoning { step, .. } | TaskStatus::Writing { step } = s
            && *step > 0
        {
            self.step = *step;
        }
        if !matches!(s, TaskStatus::Finished { .. }) {
            self.status = Some(s.clone());
        }
    }

    /// What Foxy is doing now, in a few words.
    fn now(&self) -> String {
        self.status.as_ref().map(TaskStatus::line).filter(|l| !l.trim().is_empty()).or_else(|| self.lines.back().cloned()).unwrap_or_default()
    }
}

/// Tell the face where the task stands (and the old Paused flag for the state fox).
pub(super) fn send_view(face: &Face, shared: &Shared) {
    let view = shared.control.view();
    face.send(FaceCmd::Paused(matches!(view.phase, ControlPhase::Holding | ControlPhase::Paused | ControlPhase::TookOver)));
    face.send(FaceCmd::Control(view));
}

/// Cancel the running task now: the model call and any borrow of the real input stop, cards and questions are
/// withdrawn, a spoken reply stops.
pub(super) fn abort(face: &Face, shared: &Shared, takeover: &Takeover) {
    takeover.cancel();
    for (id, tx) in shared.approvals.lock().unwrap_or_else(PoisonError::into_inner).drain() {
        face.send(FaceCmd::CancelApproval(id));
        let _ = tx.send(false);
    }
    shared.question.lock().unwrap_or_else(PoisonError::into_inner).take();
    foxy_voice::speak::stop();
}

/// Do what a transition asks for.
pub(super) fn apply(face: &Face, shared: &Arc<Shared>, effects: Vec<Effect>) {
    for e in effects {
        match e {
            Effect::Abort => {
                if let Some(tk) = shared.takeover.get() {
                    abort(face, shared, tk);
                }
            }
            Effect::Steered => {
                face.send(FaceCmd::Pose(Pose::Think));
                face.send(FaceCmd::Say(t(Msg::SteerAck).into()));
                face.send(FaceCmd::Log(format!("· {}", t(Msg::SteerAck))));
            }
            Effect::Start(request) => {
                let shown = request.lines().next().unwrap_or_default().to_string();
                face.send(FaceCmd::Log(format!("you: {shown}")));
                if let Some(tasks) = shared.tasks.get() {
                    let _ = tasks.send((request, false));
                }
            }
            Effect::Approve(allow) => {
                for (id, tx) in shared.approvals.lock().unwrap_or_else(PoisonError::into_inner).drain() {
                    face.send(FaceCmd::CancelApproval(id));
                    let _ = tx.send(allow);
                }
            }
            Effect::Answer(text) => {
                if let Some(tx) = shared.question.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    let _ = tx.send(text);
                }
            }
            Effect::SideAnswer(side, question) => side_answer(face, shared, side, question),
            Effect::GiveBack => {
                if let Some(tk) = shared.takeover.get() {
                    tk.give_back();
                }
            }
            Effect::Note(n) => note(face, &n),
        }
    }
    send_view(face, shared);
}

/// Foxy says it in his bubble and the chat's log.
fn tell(face: &Face, text: String) {
    face.send(FaceCmd::Say(text.clone()));
    face.send(FaceCmd::Log(format!("· {text}")));
}

fn note(face: &Face, n: &Note) {
    match n {
        Note::Paused => {
            face.send(FaceCmd::Pose(Pose::Shh));
            tell(face, t(Msg::StatusPaused).into());
        }
        Note::Resumed => {
            face.send(FaceCmd::Pose(Pose::Think));
            tell(face, t(Msg::GoingOn).into());
        }
        Note::Queued(what, n) => tell(face, tf(Msg::QueuedNote, &[("what", &foxy_core::clip(what, 60)), ("n", n)])),
        // The task's own ending says it stopped.
        Note::Stopped => {}
        Note::Replacing(what) => tell(face, tf(Msg::ReplacingWith, &[("what", &foxy_core::clip(what, 60))])),
        Note::TookOver => {
            face.send(FaceCmd::Pose(Pose::Shh));
            tell(face, t(Msg::StatusTookOver).into());
        }
        Note::Remind => {
            sound::play(Cue::Ask);
            tell(face, t(Msg::PauseRemind).into());
        }
        Note::StartQueued(what) => tell(face, tf(Msg::StartQueued, &[("what", &foxy_core::clip(what, 60))])),
        Note::YesIgnored => tell(face, t(Msg::YesIgnored).into()),
    }
}

/// What the user said or typed while a task runs: classified on this PC, then applied. Plain commands ("stop",
/// "wait", "continue") act at once; anything else is sorted by one small model call while the task holds (at most
/// [`ASK_MODEL_MAX`], see [`interrupt::ask_first`]), with the local verdict as the fallback.
pub(super) fn interject(face: &Face, shared: &Arc<Shared>, text: &str, source: Source) {
    face.send(FaceCmd::Log(format!("you: {text}")));
    let (goal, awaiting) = shared.control.with(|s| (s.goal().to_string(), s.awaiting()));
    let v = interrupt::classify(text, &Ctx { goal: &goal, awaiting });
    if interrupt::ask_first(text, &Ctx { goal: &goal, awaiting })
        && let Some(cfg) = config::model()
    {
        shared.control.with(|s| s.hold(HoldBy::Hotkey, Instant::now()));
        send_view(face, shared);
        let (face, shared, text) = (face.clone(), shared.clone(), text.to_string());
        std::thread::spawn(move || {
            let decided = interrupt::ask_model(&Client::new(cfg), &goal, &text, ASK_MODEL_MAX);
            if std::env::var_os("FOXY_DEBUG").is_some() {
                face.send(FaceCmd::Log(format!("· interjection: {} locally, {:?} by the model", v.intent.name(), decided.map(Intent::name))));
            }
            let v = match decided {
                Some(i) => interrupt::decided(&text, v, i),
                None => v,
            };
            heard(&face, &shared, &v, source);
        });
        return;
    }
    heard(&face.clone(), shared, &v, source);
}

fn heard(face: &Face, shared: &Arc<Shared>, v: &Verdict, source: Source) {
    // A spoken reply: real words end it, noise brings it back.
    if v.intent == Intent::Noise {
        unduck(shared);
    } else {
        *shared.ducked.lock().unwrap_or_else(PoisonError::into_inner) = None;
        foxy_voice::speak::stop();
    }
    let fx = shared.control.with(|s| s.heard(v, source, Instant::now()));
    apply(face, shared, fx);
}

/// Words while no task runs: "continue" picks a stopped task up again, "yes" starts the request lined up next.
/// False when they are a plain new request.
pub(super) fn idle_words(face: &Face, shared: &Arc<Shared>, text: &str, source: Source) -> bool {
    let v = interrupt::classify(text, &Ctx::default());
    if !matches!(v.intent, Intent::Resume | Intent::Yes | Intent::Noise) {
        shared.control.with(|s| s.heard(&v, source, Instant::now()));
        return false;
    }
    let fx = shared.control.with(|s| s.heard(&v, source, Instant::now()));
    if fx.is_empty() {
        return false;
    }
    face.send(FaceCmd::Log(format!("you: {text}")));
    apply(face, shared, fx);
    true
}

/// The local time or date, as Windows writes it for the user.
pub(crate) fn clock(date: bool) -> String {
    use windows::Win32::Globalization::{DATE_LONGDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
    use windows::core::PCWSTR;
    let mut buf = [0u16; 128];
    // SAFETY: the buffer is valid for its length; null locale and format mean the user's defaults, now.
    let n = unsafe {
        if date {
            GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null())
        } else {
            GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut buf))
        }
    };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

/// Answer a side question without touching the task: the time, the date and the task's progress locally; anything
/// else with a separate light model call that knows the task and its progress.
fn side_answer(face: &Face, shared: &Arc<Shared>, side: Side, question: String) {
    let (now, step, lines) = {
        let p = shared.progress.lock().unwrap_or_else(PoisonError::into_inner);
        (p.now(), p.step, p.lines.iter().cloned().collect::<Vec<_>>())
    };
    let answer = match side {
        Side::Time => Some(tf(Msg::SideTime, &[("time", &clock(false))])),
        Side::Date => Some(tf(Msg::SideDate, &[("date", &clock(true))])),
        Side::Status if !now.is_empty() => Some(tf(Msg::SideNow, &[("what", &now)])),
        Side::Eta => Some(tf(Msg::SideEta, &[("n", &step.max(1))])),
        _ => None,
    };
    if let Some(a) = answer {
        face.send(FaceCmd::Say(a.clone()));
        face.send(FaceCmd::Log(format!("foxy: {a}")));
        return;
    }
    let Some(cfg) = config::model() else { return };
    let goal = shared.control.with(|s| s.goal().to_string());
    let face = face.clone();
    std::thread::spawn(move || {
        let progress = if lines.is_empty() { now } else { lines.join(" / ") };
        match interrupt::side_answer(&Client::new(cfg), &goal, &progress, &question, &AtomicBool::new(false)) {
            Ok(a) if !a.is_empty() => {
                face.send(FaceCmd::Say(a.clone()));
                face.send(FaceCmd::Log(format!("foxy: {a}")));
            }
            Ok(_) => {}
            Err(e) => face.send(FaceCmd::Log(format!("✗ {e:#}"))),
        }
    });
}

/// The user starts talking while Foxy reads a reply aloud: turn it down (it comes back if no words follow).
pub(super) fn duck(shared: &Shared) {
    if foxy_voice::speak::speaking() {
        foxy_voice::speak::duck(true);
        *shared.ducked.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }
}

/// No words came: the reply that was turned down comes back to its volume.
pub(super) fn unduck(shared: &Shared) {
    if shared.ducked.lock().unwrap_or_else(PoisonError::into_inner).take().is_some() {
        foxy_voice::speak::duck(false);
    }
}

/// The ticker: holds lapse, a long pause reminds once, a takeover click pauses the task, a turned-down reply
/// comes back, and the face hears every change of state (also those made on the voice threads).
pub(super) fn start_ticker(face: &Face, shared: &Arc<Shared>) {
    let (face, shared) = (face.clone(), shared.clone());
    let _ = std::thread::Builder::new().name("foxy-control".into()).spawn(move || {
        let mut shown = View::default();
        loop {
            std::thread::sleep(TICK);
            let now = Instant::now();
            let talking = shared.taking.load(Ordering::SeqCst) || shared.transcribing.load(Ordering::SeqCst);
            let mut fx = Vec::new();
            if let Some(tk) = shared.takeover.get()
                && tk.yielded()
                && shared.running.load(Ordering::SeqCst)
            {
                fx.extend(shared.control.with(|s| s.took_over(now)));
            }
            fx.extend(shared.control.with(|s| s.tick(now, talking)));
            let ducked = *shared.ducked.lock().unwrap_or_else(PoisonError::into_inner);
            if ducked.is_some_and(|d| now.duration_since(d) >= DUCK_MAX) && !talking {
                unduck(&shared);
            }
            if !fx.is_empty() {
                apply(&face, &shared, fx);
            }
            let view = shared.control.view();
            if view != shown {
                send_view(&face, &shared);
                shown = view;
            }
        }
    });
}
