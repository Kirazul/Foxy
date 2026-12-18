//! What Foxy is doing right now during a task, as one small event the UI can show at all times (a status chip,
//! the bubble, the chat's status line) and the logs can record.
//!
//! The agent reports a new [`TaskStatus`] every time its phase changes: a model call starts (`Thinking`), the
//! screen is read (`Looking`), an action runs (`Acting`), an app is given time (`WaitingForApp`), or it is the
//! user's turn (`WaitingForYou`). A watchdog reports `Stalled` when one phase runs far longer than it should, so
//! the UI never shows a silent "Waiting…".

use serde::{Deserialize, Serialize};

use crate::i18n::{Msg, t, tf};

/// Why Foxy waits for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UserWait {
    /// An Allow / Deny card is up.
    Approval,
    /// Foxy asked a question (ask_user).
    Question,
    /// The user is talking to Foxy; the task holds its next action until the words are in.
    Talking,
    /// The user said "wait": nothing happens until they say "continue".
    Paused,
    /// The user clicked while Foxy worked next to them: the PC is theirs until they give it back.
    TookOver,
}

/// One phase of a running task. Sent on every change; the newest one is what Foxy is doing now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskStatus {
    /// A model call was sent and the model service hasn't started answering yet (network, queue). `step` counts
    /// the model calls of this task (1 = the first).
    Thinking { step: u32 },
    /// The model is reasoning; `thought` is the latest line of its summarized reasoning (may be empty at first).
    Reasoning { step: u32, thought: String },
    /// The model has finished reasoning and is writing its answer or its next actions.
    Writing { step: u32 },
    /// Reading the screen: the UI Automation table, a screenshot or OCR.
    Looking,
    /// Acting on the PC; `what` is short and already in the user's words ("Clicking \"Save\"").
    Acting { what: String },
    /// Giving an app time: loading, settling after an action, or a wait the model asked for.
    WaitingForApp { what: String },
    /// The user's turn: nothing happens until they answer, or until it times out.
    WaitingForYou { why: UserWait },
    /// A model call failed (rate limit, server error, a stalled stream) and is tried again in `seconds`.
    Retrying { seconds: u32 },
    /// The watchdog: the phase `during` has run for `seconds` without progress. Sent once per phase; the task
    /// carries on unless the hard limit is reached, which ends it with a message saying where it got stuck.
    Stalled { seconds: u32, during: String },
    /// The task ended: the UI can clear the status.
    Finished { success: bool },
}

impl TaskStatus {
    /// A stable name for the kind of status (logs, tests, UI styling): "thinking", "looking", "acting",
    /// "waiting_app", "waiting_you", "retrying", "stalled", "finished".
    pub fn kind(&self) -> &'static str {
        match self {
            TaskStatus::Thinking { .. } => "thinking",
            TaskStatus::Reasoning { .. } => "reasoning",
            TaskStatus::Writing { .. } => "writing",
            TaskStatus::Looking => "looking",
            TaskStatus::Acting { .. } => "acting",
            TaskStatus::WaitingForApp { .. } => "waiting_app",
            TaskStatus::WaitingForYou { .. } => "waiting_you",
            TaskStatus::Retrying { .. } => "retrying",
            TaskStatus::Stalled { .. } => "stalled",
            TaskStatus::Finished { .. } => "finished",
        }
    }

    /// One short line in the interface language, e.g. "Thinking…", "Clicking \"Save\"", "Waiting for your OK…".
    pub fn line(&self) -> String {
        match self {
            TaskStatus::Thinking { .. } => t(Msg::StatusAsking).into(),
            TaskStatus::Reasoning { thought, .. } if thought.is_empty() => t(Msg::StatusThinking).into(),
            TaskStatus::Reasoning { thought, .. } => tf(Msg::StatusReasoning, &[("what", thought)]),
            TaskStatus::Writing { .. } => t(Msg::StatusWriting).into(),
            TaskStatus::Looking => t(Msg::StatusLooking).into(),
            TaskStatus::Acting { what } => what.clone(),
            TaskStatus::WaitingForApp { what } if what.is_empty() => t(Msg::Waiting).into(),
            TaskStatus::WaitingForApp { what } => what.clone(),
            TaskStatus::WaitingForYou { why: UserWait::Approval } => t(Msg::StatusYourOk).into(),
            TaskStatus::WaitingForYou { why: UserWait::Question } => t(Msg::StatusYourAnswer).into(),
            TaskStatus::WaitingForYou { why: UserWait::Talking } => t(Msg::WaitWhileTalking).into(),
            TaskStatus::WaitingForYou { why: UserWait::Paused } => t(Msg::StatusPaused).into(),
            TaskStatus::WaitingForYou { why: UserWait::TookOver } => t(Msg::StatusTookOver).into(),
            TaskStatus::Retrying { seconds } => tf(Msg::StatusRetrying, &[("s", seconds)]),
            TaskStatus::Stalled { seconds, during } => tf(Msg::StatusStalled, &[("s", seconds), ("what", during)]),
            TaskStatus::Finished { .. } => String::new(),
        }
    }

    /// True while it is the user's turn: no watchdog limit applies then.
    pub fn users_turn(&self) -> bool {
        matches!(self, TaskStatus::WaitingForYou { .. })
    }
}

/// Where an interruptible task stands, for the face (see `foxy_brain::interrupt::control`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ControlPhase {
    #[default]
    Idle,
    /// Working.
    Running,
    /// The user is talking: the next action waits for their words.
    Holding,
    /// "Wait": nothing until "continue" (the face offers Resume).
    Paused,
    /// The user clicked while Foxy worked: "You took over · Give back".
    TookOver,
    /// An approval card or a question is up.
    Awaiting,
    /// Being stopped.
    Stopping,
}

/// What the face shows of the interruption state: the phase, the requests lined up (oldest first; each gets ✕
/// and "Do now"), the request a Resume button would pick up again after a stop, and the running task's request
/// (what "Paused" or "You took over" is about).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlView {
    pub phase: ControlPhase,
    pub queue: Vec<String>,
    pub resumable: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_a_kind_and_a_line() {
        let all = [
            TaskStatus::Thinking { step: 1 },
            TaskStatus::Reasoning { step: 1, thought: String::new() },
            TaskStatus::Reasoning { step: 1, thought: "Finding the Save button".into() },
            TaskStatus::Writing { step: 1 },
            TaskStatus::Looking,
            TaskStatus::Acting { what: "Clicking \"OK\"".into() },
            TaskStatus::WaitingForApp { what: String::new() },
            TaskStatus::WaitingForYou { why: UserWait::Approval },
            TaskStatus::WaitingForYou { why: UserWait::Question },
            TaskStatus::WaitingForYou { why: UserWait::Talking },
            TaskStatus::WaitingForYou { why: UserWait::Paused },
            TaskStatus::WaitingForYou { why: UserWait::TookOver },
            TaskStatus::Retrying { seconds: 3 },
            TaskStatus::Stalled { seconds: 20, during: "Clicking \"OK\"".into() },
        ];
        for s in &all {
            assert!(!s.kind().is_empty());
            assert!(!s.line().trim().is_empty(), "{s:?}");
        }
        assert!(TaskStatus::Stalled { seconds: 20, during: "x".into() }.line().contains("20"));
        assert!(TaskStatus::WaitingForYou { why: UserWait::Talking }.users_turn());
        assert!(!TaskStatus::Looking.users_turn());
        assert!(TaskStatus::Reasoning { step: 1, thought: "Finding the Save button".into() }.line().contains("Save button"));
    }
}
