//! The task's pulse: what Foxy is doing right now (a [`TaskStatus`] for the face and the command line) and a
//! watchdog that notices when one phase takes far too long.
//!
//! Every wait inside a task has its own limit already (model calls, UI Automation, the wait tool…). The
//! watchdog is the last line: after `warn` in one phase it tells the user what Foxy is still waiting for, and
//! after `hard` it stops the task (the task then ends with a clear "I got stuck while …" message), so a task
//! never sits in "Thinking" or "Looking" forever, whatever hangs underneath.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use foxy_core::{TaskStatus, UserWait};

use super::Host;

/// (warn after, stop after) for one phase; None: no limit (the user's turn, finished).
pub(crate) type Limits = fn(&TaskStatus) -> Option<(Duration, Duration)>;

pub(crate) fn default_limits(s: &TaskStatus) -> Option<(Duration, Duration)> {
    let secs = |w, h| Some((Duration::from_secs(w), Duration::from_secs(h)));
    match s {
        // A model call gives up by itself after 150 s (retries included).
        TaskStatus::Thinking { .. } | TaskStatus::Reasoning { .. } | TaskStatus::Writing { .. } => secs(20, 180),
        // UI Automation transactions time out after 2 s; a full read is well under 10 s.
        TaskStatus::Looking => secs(8, 40),
        TaskStatus::Acting { .. } => secs(12, 60),
        // The wait tool waits 15 s at most, a launch 3 s.
        TaskStatus::WaitingForApp { .. } => secs(20, 75),
        TaskStatus::Retrying { .. } => secs(60, 120),
        TaskStatus::WaitingForYou { .. } | TaskStatus::Stalled { .. } | TaskStatus::Finished { .. } => None,
    }
}

struct Beat {
    status: TaskStatus,
    since: Instant,
    warned: bool,
}

pub(crate) struct Pulse<'a> {
    host: &'a dyn Host,
    beat: Mutex<Beat>,
    limits: Limits,
    stalled: Mutex<Option<String>>,
    over: AtomicBool,
    /// The model's summarized reasoning so far in this call, and when its shown line last changed.
    thought: Mutex<(String, Option<Instant>)>,
}

/// How far a model call has come, as its answer streams in.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ModelProgress<'s> {
    /// The service started answering.
    Started,
    /// More of its summarized reasoning.
    Thought(&'s str),
    /// It writes its answer or its actions.
    Writing,
}

/// The shown line changes at most this often, so it can be read.
const THOUGHT_EVERY: Duration = Duration::from_millis(400);

/// The line of `buf` (the model's reasoning so far) worth showing: its latest complete sentence, else what it is
/// writing now once it says enough, at most ~90 characters, cut at a word.
pub(crate) fn thought_line(buf: &str) -> String {
    let text = buf.split_whitespace().collect::<Vec<_>>().join(" ");
    // Byte offsets just past each sentence end ("." "!" "?" followed by a space or the end).
    let ends: Vec<usize> = text
        .char_indices()
        .filter(|&(i, c)| matches!(c, '.' | '!' | '?') && text[i + 1..].chars().next().is_none_or(char::is_whitespace))
        .map(|(i, _)| i + 1)
        .collect();
    let pick = match ends.len() {
        0 if text.chars().count() >= 30 => text.as_str(),
        0 => "",
        n => {
            let end = ends[n - 1];
            // The last whole sentence; a very short one ("Next.") takes the sentence before it along.
            let mut start = if n >= 2 { ends[n - 2] } else { 0 };
            if end - start < 12 && n >= 3 {
                start = ends[n - 3];
            }
            &text[start..end]
        }
    };
    let partial = ends.is_empty();
    let pick = pick.trim().trim_end_matches(['.', '!', '?']).trim();
    if pick.chars().count() <= 90 {
        // A sentence still being written ends with "…", so it doesn't read as finished.
        return if partial && !pick.is_empty() { format!("{pick}…") } else { pick.to_string() };
    }
    let cut: String = pick.chars().take(88).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
    format!("{cut}…")
}

impl<'a> Pulse<'a> {
    pub fn new(host: &'a dyn Host) -> Pulse<'a> {
        Pulse::with_limits(host, default_limits)
    }

    pub fn with_limits(host: &'a dyn Host, limits: Limits) -> Pulse<'a> {
        let beat = Beat { status: TaskStatus::Thinking { step: 0 }, since: Instant::now(), warned: false };
        Pulse {
            host,
            beat: Mutex::new(beat),
            limits,
            stalled: Mutex::new(None),
            over: AtomicBool::new(false),
            thought: Mutex::new((String::new(), None)),
        }
    }

    /// Foxy is now doing `status`. The same status again keeps its clock running.
    pub fn set(&self, status: TaskStatus) {
        let mut b = self.beat.lock().unwrap_or_else(|p| p.into_inner());
        if b.status == status {
            return;
        }
        *b = Beat { status: status.clone(), since: Instant::now(), warned: false };
        drop(b);
        self.host.status(&status);
    }

    /// A model call made progress: shows "Thinking: <its latest line of reasoning>" while it reasons and "Deciding
    /// what to do" while it writes, so a long call never looks stuck. Only for the call in flight (Thinking,
    /// Reasoning or Writing); anything else (an action already running) is left alone.
    pub fn model(&self, p: ModelProgress) {
        let step = match &self.beat.lock().unwrap_or_else(|e| e.into_inner()).status {
            TaskStatus::Thinking { step } | TaskStatus::Reasoning { step, .. } | TaskStatus::Writing { step } => *step,
            _ => return,
        };
        let mut th = self.thought.lock().unwrap_or_else(|e| e.into_inner());
        match p {
            ModelProgress::Started => {
                *th = (String::new(), None);
                drop(th);
                self.set(TaskStatus::Reasoning { step, thought: String::new() });
            }
            ModelProgress::Thought(t) => {
                th.0.push_str(t);
                if th.1.is_some_and(|at| at.elapsed() < THOUGHT_EVERY) {
                    return;
                }
                let line = thought_line(&th.0);
                if line.is_empty() {
                    return;
                }
                th.1 = Some(Instant::now());
                drop(th);
                self.set(TaskStatus::Reasoning { step, thought: line });
            }
            ModelProgress::Writing => {
                drop(th);
                self.set(TaskStatus::Writing { step });
            }
        }
    }

    /// The phase the watchdog stopped the task in, if it did.
    pub fn stalled(&self) -> Option<String> {
        self.stalled.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Ends [`Pulse::watch`].
    pub fn finish(&self, success: bool) {
        self.over.store(true, Ordering::SeqCst);
        self.host.status(&TaskStatus::Finished { success });
    }

    /// The watchdog: checks the current phase four times a second until [`Pulse::finish`]. Past the phase's
    /// warning time it tells the user (once per phase); past its hard limit it sets `cancel`.
    pub fn watch(&self, cancel: &AtomicBool) {
        while !self.over.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(250));
            let mut b = self.beat.lock().unwrap_or_else(|p| p.into_inner());
            let Some((warn, hard)) = (self.limits)(&b.status) else { continue };
            let waited = b.since.elapsed();
            let during = describe(&b.status);
            if waited >= hard {
                *self.stalled.lock().unwrap_or_else(|p| p.into_inner()) = Some(during.clone());
                b.since = Instant::now() + Duration::from_secs(3600); // once
                drop(b);
                self.host.status(&TaskStatus::Stalled { seconds: waited.as_secs() as u32, during });
                cancel.store(true, Ordering::SeqCst);
            } else if waited >= warn && !b.warned {
                b.warned = true;
                drop(b);
                self.host.status(&TaskStatus::Stalled { seconds: waited.as_secs() as u32, during });
            }
        }
    }
}

/// A few words for "still on it after 20 s: <what>".
fn describe(s: &TaskStatus) -> String {
    match s {
        TaskStatus::Thinking { .. } | TaskStatus::Retrying { .. } => "waiting for the model".into(),
        TaskStatus::Reasoning { .. } => "the model thinking".into(),
        TaskStatus::Writing { .. } => "the model writing its answer".into(),
        TaskStatus::Looking => "reading the screen".into(),
        TaskStatus::Acting { what } | TaskStatus::WaitingForApp { what } if !what.is_empty() => what.clone(),
        TaskStatus::Acting { .. } => "acting".into(),
        TaskStatus::WaitingForApp { .. } => "waiting for the app".into(),
        TaskStatus::WaitingForYou { why: UserWait::Approval } => "waiting for your OK".into(),
        TaskStatus::WaitingForYou { .. } => "waiting for you".into(),
        TaskStatus::Stalled { during, .. } => during.clone(),
        TaskStatus::Finished { .. } => String::new(),
    }
}

#[cfg(test)]
mod thought_tests {
    use super::thought_line;

    #[test]
    fn the_shown_thought_is_a_short_whole_sentence() {
        assert_eq!(thought_line("I'm look"), "");
        assert_eq!(thought_line("I'm looking for the Save button in Paint's File menu"), "I'm looking for the Save button in Paint's File menu…");
        assert_eq!(thought_line("I'm looking for the Save button. "), "I'm looking for the Save button");
        assert_eq!(
            thought_line("The user wants a circle. I'll pick the ellipse tool first, then drag on the canvas. Next"),
            "I'll pick the ellipse tool first, then drag on the canvas"
        );
        let long = "word ".repeat(40);
        let line = thought_line(&long);
        assert!(line.chars().count() <= 90 && line.ends_with('…'), "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxy_core::{Pose, Rect};

    #[derive(Default)]
    struct Seen(Mutex<Vec<TaskStatus>>);
    impl Host for Seen {
        fn say(&self, _: &str) {}
        fn pose(&self, _: Pose) {}
        fn target(&self, _: Rect) {}
        fn approve(&self, _: &str, _: &str) -> bool {
            false
        }
        fn ask(&self, _: &str) -> Option<String> {
            None
        }
        fn driving(&self, _: bool) {}
        fn status(&self, s: &TaskStatus) {
            self.0.lock().unwrap().push(s.clone());
        }
    }

    fn quick(s: &TaskStatus) -> Option<(Duration, Duration)> {
        match s {
            TaskStatus::WaitingForYou { .. } => None,
            _ => Some((Duration::from_millis(300), Duration::from_millis(700))),
        }
    }

    #[test]
    fn a_hung_phase_is_reported_then_stopped() {
        let host = Seen::default();
        let pulse = Pulse::with_limits(&host, quick);
        let cancel = AtomicBool::new(false);
        let t = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| pulse.watch(&cancel));
            pulse.set(TaskStatus::Looking);
            // A fake UI Automation call that never returns on its own: it only stops when cancelled.
            while !cancel.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(20));
            }
            pulse.finish(false);
        });
        assert!(cancel.load(Ordering::SeqCst));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert_eq!(pulse.stalled().as_deref(), Some("reading the screen"));
        let seen = host.0.lock().unwrap();
        let stalls = seen.iter().filter(|s| matches!(s, TaskStatus::Stalled { .. })).count();
        assert_eq!(stalls, 2, "a warning, then the stop: {seen:?}");
        assert_eq!(seen.last(), Some(&TaskStatus::Finished { success: false }));
    }

    #[test]
    fn progress_and_the_users_turn_never_trip_it() {
        let host = Seen::default();
        let pulse = Pulse::with_limits(&host, quick);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| pulse.watch(&cancel));
            for step in 0..6 {
                pulse.set(TaskStatus::Thinking { step });
                std::thread::sleep(Duration::from_millis(150));
            }
            pulse.set(TaskStatus::WaitingForYou { why: UserWait::Approval });
            std::thread::sleep(Duration::from_millis(1000));
            pulse.finish(true);
        });
        assert!(!cancel.load(Ordering::SeqCst));
        assert!(pulse.stalled().is_none());
    }
}
