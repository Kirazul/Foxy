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
    /// The user is talking or typing to Foxy; the task is paused.
    Talking,
}

/// One phase of a running task. Sent on every change; the newest one is what Foxy is doing now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskStatus {
    /// A model call is in flight. `step` counts the model calls of this task (1 = the first).
    Thinking { step: u32 },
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
            TaskStatus::Thinking { .. } => t(Msg::StatusThinking).into(),
            TaskStatus::Looking => t(Msg::StatusLooking).into(),
            TaskStatus::Acting { what } => what.clone(),
            TaskStatus::WaitingForApp { what } if what.is_empty() => t(Msg::Waiting).into(),
            TaskStatus::WaitingForApp { what } => what.clone(),
            TaskStatus::WaitingForYou { why: UserWait::Approval } => t(Msg::StatusYourOk).into(),
            TaskStatus::WaitingForYou { why: UserWait::Question } => t(Msg::StatusYourAnswer).into(),
            TaskStatus::WaitingForYou { why: UserWait::Talking } => t(Msg::WaitWhileTalking).into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_a_kind_and_a_line() {
        let all = [
            TaskStatus::Thinking { step: 1 },
            TaskStatus::Looking,
            TaskStatus::Acting { what: "Clicking \"OK\"".into() },
            TaskStatus::WaitingForApp { what: String::new() },
            TaskStatus::WaitingForYou { why: UserWait::Approval },
            TaskStatus::WaitingForYou { why: UserWait::Question },
            TaskStatus::WaitingForYou { why: UserWait::Talking },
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
    }
}
