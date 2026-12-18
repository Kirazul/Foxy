//! The agent loop: look at the screen, ask the model, check each action with the guard, act, repeat.
//!
//! With the shared cursor (the default) actions go through [`shared`]: Foxy works in his own window with his own
//! pointer and leaves the user's mouse, keyboard and window in front alone whenever he can.

mod act;
mod aware;
mod live;
mod pulse;
mod replay;
mod screens;
mod shared;
mod web;

pub use act::run_tool;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_core::i18n::{self, Msg, t, tf};
use foxy_core::{Element, Level, Pose, Rect, Risk, Scene, TaskStatus, UserWait, clip};
use foxy_eyes::{Eyes, SnapshotOptions};
use foxy_guard::{Takeover, Verdict};
use foxy_hands::{Button, Cancelled, Modifier};
use serde_json::{Value, json};

use self::shared::{Desk, Path};
use crate::llm::{Client, Event, Opts, Reply, ToolCall};
use crate::router;
use crate::{knowledge, prompt, tools};

const MAX_STEPS: usize = 40;
const SCENE_ELEMENTS: usize = 140;
const SETTLE_MAX: Duration = Duration::from_millis(1500);
const OLD_SCREEN: &str = "(older screen omitted)";
const CHECK_DONE: &str = "Quick check before I accept that: look at the fresh screen that follows. Count \
evidence from this screen and from what you saw earlier in this task (for example a result you read before \
closing a window). If the task is complete, call done again now with a summary that includes any answer the user \
asked for. Only keep working if something the user asked for is really missing; never redo finished steps. A send, \
delete, purchase or save whose result said unverified is not a success until this screen shows it done.";
const CHECK_PLAIN: &str = "Your last reply was empty. If the task is finished, call done (success true or false) \
with a short summary for the user, including any answer they asked for. Otherwise continue with the tools.";
/// How long the screen may look unchanged after an action before we accept that nothing happened.
const REACT_GRACE: Duration = Duration::from_millis(400);
/// Added to the screen after two steps in a row whose actions changed nothing.
const NO_EFFECT: &str = "Note: your last two rounds of actions changed nothing on screen. Try a different approach: a \
keyboard shortcut, a direct address or deep link with launch_app, a different element, scrolling, or see_screen to look \
at the pixels. If you are unsure what the user wants, ask_user one short question instead of guessing again.";
/// Longest side of an attached screenshot, in pixels.
const SHOT_MAX_SIDE: u32 = 1280;
/// A scene with fewer named elements than this is "poor": a screenshot is attached automatically.
const POOR_SCENE_NAMES: usize = 8;
/// Apps that draw everything themselves (remote desktops, VMs), where the element table never says much.
const VISUAL_PROCESSES: &[&str] =
    &["mstsc.exe", "msrdc.exe", "vmconnect.exe", "vncviewer.exe", "anydesk.exe", "teamviewer.exe", "parsecd.exe"];
const OLD_SHOT: &str = "(older screenshot omitted)";
/// Added to the screen when the same round of actions keeps coming back (going in circles, even if the screen
/// changes each time, e.g. opening and closing the same menu).
const LOOPING: &str = "Note: you are repeating the same actions without getting closer to the goal. Stop and rethink: \
re-read the task, look at what is on screen now, and take a different route (keyboard, launch_app, another \
element, see_screen). If it can't be done, call done with success false and say why.";
/// Steps left when Foxy reminds the model to wrap up.
const BUDGET_WARN: usize = 8;
const BUDGET: &str = "Note: only a few steps are left. Finish the essential part now, or call done with what you have \
(success false if the goal isn't reached) and tell the user what is left.";
/// Sent once when a reply has no tool call and reads like an announcement ("I'll open Notepad") rather than an answer.
const CHECK_INTENT: &str = "You described what you will do but called no tool. Do it now with the tools, or, if the task \
is already finished, call done with the summary.";
/// Told to the model when the screen changed while the task was paused (the user may have done something).
const CHANGED_WHILE_PAUSED: &str = "Note: you were paused, and the screen changed meanwhile (the user may have done something). \
Look at this screen before you go on; do not redo what is already done.";
/// The rest of a batch after a pause during which the screen changed.
const STALE_AFTER_PAUSE: &str = "skipped: the task was paused and the screen changed meanwhile; check the new screen first";
/// How long launch_app waits for the launched window to come to the front.
const LAUNCH_WAIT: Duration = Duration::from_millis(3000);
const NO_VISION: &str = "(screenshot removed: this model can't read images)";
/// Most characters of a page's text fetched at once, and given to the model per read_text call.
const PAGE_TEXT_FETCH: usize = 200_000;
const PAGE_TEXT_MAX: usize = 6000;
/// Below this many characters a document's text is treated as unreadable and OCR is used instead.
const PAGE_TEXT_MIN: usize = 40;
/// Most arrow-key presses used to move one slider.
const MAX_SLIDER_PRESSES: usize = 100;

/// What the agent needs from the app: Foxy's face, approvals and questions.
pub trait Host: Send + Sync {
    /// Short status line for Foxy's bubble and the log.
    fn say(&self, text: &str);
    fn pose(&self, pose: Pose);
    /// Where on screen the work is, so Foxy can pick an edge near it.
    fn target(&self, rect: Rect);
    /// Ask the user to allow a risky action. Blocks until answered.
    fn approve(&self, action: &str, reason: &str) -> bool;
    /// Ask the user a question. Blocks; None if they didn't answer.
    fn ask(&self, question: &str) -> Option<String>;
    /// Foxy starts (true) or stops (false) driving the mouse and keyboard.
    fn driving(&self, on: bool);
    /// The result of one tool call (for logs and the command line). Optional.
    fn result(&self, _tool: &str, _text: &str) {}
    /// Extra detail for debugging (the model's words, the screen it sees). Optional.
    fn debug(&self, _text: &str) {}
    /// The user's name, if they gave one, so Foxy can address them. Optional.
    fn user_name(&self) -> Option<String> {
        None
    }
    /// Earlier turns of this conversation, oldest first: (what the user asked, what Foxy answered). Lets the
    /// user follow up ("now close it", "and the other one?"). Optional.
    fn earlier(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The task must not act now (the user is talking to Foxy, said "wait", or took over) until this turns false.
    /// It may stay true for as long as the user wants; the host ends it. Optional.
    fn paused(&self) -> bool {
        false
    }
    /// Why the task waits while [`Host::paused`] (for the status line). Optional.
    fn pause_why(&self) -> UserWait {
        UserWait::Talking
    }
    /// Something the user said waits in [`Host::interjection`]: a model call in flight is dropped and asked again
    /// with it, and an approval isn't asked before the task has read it. Optional.
    fn steer_pending(&self) -> bool {
        false
    }
    /// Something the user said or typed while the task runs, oldest first, to take into account now. Optional.
    fn interjection(&self) -> Option<String> {
        None
    }
    /// What Foxy is doing now (thinking, looking, acting, waiting for the app or for the user, stalled…), each
    /// time it changes. For a status line; the bubble still gets [`Host::say`]. Optional.
    fn status(&self, _status: &TaskStatus) {}
}

/// How a task ended.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub success: bool,
    pub summary: String,
    pub steps: usize,
    pub tokens: u64,
    pub seconds: f32,
    /// Screenshots sent to the model.
    pub screenshots: usize,
}

struct Run<'a> {
    eyes: &'a mut Eyes,
    host: &'a dyn Host,
    takeover: &'a Takeover,
    pulse: &'a pulse::Pulse<'a>,
    cancel: std::sync::Arc<AtomicBool>,
    /// Foxy's window and route memory with the shared cursor; None when Foxy drives the real mouse.
    desk: Option<Desk>,
    scene: Scene,
    last_calls: Vec<String>,
    read_only: bool,
    /// The model asked for a screenshot with see_screen; attached to the next screen.
    want_shot: bool,
    /// see_screen zoom: the screen area to show at full resolution instead of the whole window.
    want_zoom: Option<Rect>,
    /// Where the latest attached screenshot came from, to turn image points back into screen points.
    shot: Option<Shot>,
    /// False once the provider has refused an image: no screenshots for the rest of the task.
    vision: bool,
    /// The screen has been read at least once in this task (it isn't before the model asks for it or acts).
    looked: bool,
    /// The screen was read during the last action, after it acted: the next action of the batch can use it.
    fresh: bool,
    /// When the last action finished, so settling doesn't wait twice for an app to react.
    acted_at: Option<Instant>,
    /// Foxy's own browser, for web pages (see [`web`]).
    web: web::Web,
    /// Screenshots attached so far.
    shots: usize,
}

/// An attached screenshot: `w` x `h` image pixels showing the screen area `rect`.
#[derive(Clone, Copy, Debug)]
struct Shot {
    rect: Rect,
    w: u32,
    h: u32,
}

impl Shot {
    /// The screen point under an image point (clamped to the image).
    fn to_screen(self, ix: i64, iy: i64) -> (i32, i32) {
        let map = |i: i64, size: u32, origin: i32, span: i32| {
            let i = i.clamp(0, size.saturating_sub(1) as i64) as f64;
            origin + ((i + 0.5) * span as f64 / size.max(1) as f64) as i32
        };
        (map(ix, self.w, self.rect.x, self.rect.w), map(iy, self.h, self.rect.y, self.rect.h))
    }
}

/// When screenshots are attached without the model asking: `FOXY_VISION=off` never, `always` every step,
/// anything else only when the element table is poor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoShots {
    Off,
    Poor,
    Always,
}

fn auto_shots_from_env() -> AutoShots {
    match std::env::var("FOXY_VISION").unwrap_or_default().trim().to_lowercase().as_str() {
        "off" | "0" | "false" | "no" => AutoShots::Off,
        "always" => AutoShots::Always,
        _ => AutoShots::Poor,
    }
}

/// Tools that change something on the PC. In read-only mode (`FOXY_READ_ONLY=1`) they are refused.
const ACTING_TOOLS: &[&str] = &[
    "click", "type_text", "press_keys", "scroll", "launch_app", "focus_window", "set_value", "drag", "draw", "hover", "clipboard", "window",
    "run_workflow", "find_item",
    "navigate", "upload", "find_text",
];

fn read_only_from_env() -> bool {
    std::env::var("FOXY_READ_ONLY").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// Run one task to the end. Call on a worker thread that owns `eyes`.
///
/// A watchdog runs beside the task (see [`pulse`]): the host hears what Foxy is doing ([`Host::status`]), and a
/// phase that hangs far past its limits stops the task with a clear "I got stuck while …".
pub fn run_task(goal: &str, client: &Client, eyes: &mut Eyes, host: &dyn Host, takeover: &Takeover) -> Outcome {
    let pulse = pulse::Pulse::new(host);
    let token = takeover.token();
    // Hears app changes during the task only (see `aware`).
    let _bus = aware::Bus::start();
    crate::learn::begin(goal, &host.earlier());
    let mut outcome = std::thread::scope(|s| {
        s.spawn(|| pulse.watch(&token));
        let o = run_steps(goal, client, eyes, host, takeover, &pulse);
        pulse.finish(o.success);
        o
    });
    let stalled = pulse.stalled();
    if let Some(during) = &stalled {
        outcome.success = false;
        outcome.summary = tf(Msg::Stuck, &[("what", during)]);
    }
    crate::learn::finish(learn_end(&outcome, token.load(Ordering::SeqCst)), outcome.steps, outcome.seconds, outcome.tokens, stalled.is_some());
    crate::clocks::task(goal, &outcome);
    outcome
}

/// How a task ended, for learning from it.
fn learn_end(o: &Outcome, cancelled: bool) -> crate::learn::End {
    use crate::learn::End;
    if o.success {
        End::Success
    } else if cancelled || o.summary == t(Msg::StoppedTakeover) || o.summary == t(Msg::Stopped) {
        End::Stopped
    } else if o.steps == 0 {
        End::Error
    } else {
        End::Failed
    }
}

/// What the stream of one model answer came to.
enum Flow {
    /// The task ended while the answer was still arriving (done, a stop).
    End(Outcome),
    /// The whole answer, and the result of each tool call that already ran, in order.
    Reply(Result<Reply>, Vec<Value>),
}

/// What the model thread hands over while its answer arrives.
enum Piece {
    Text(String),
    Tool(ToolCall),
}

fn run_steps(goal: &str, client: &Client, eyes: &mut Eyes, host: &dyn Host, takeover: &Takeover, pulse: &pulse::Pulse) -> Outcome {
    let started = Instant::now();
    takeover.reset();
    let shared = foxy_core::ghost::enabled();
    takeover.share(shared);
    // Foxy's own pointer goes away whichever way the task ends.
    struct HidePointer;
    impl Drop for HidePointer {
        fn drop(&mut self) {
            foxy_core::ghost::hide();
        }
    }
    let _pointer = HidePointer;
    let mut run = Run {
        eyes,
        host,
        takeover,
        pulse,
        cancel: takeover.token(),
        desk: shared.then(Desk::new),
        scene: Scene::default(),
        last_calls: Vec::new(),
        read_only: read_only_from_env(),
        want_shot: false,
        want_zoom: None,
        shot: None,
        vision: true,
        looked: false,
        fresh: false,
        acted_at: None,
        web: web::Web::for_task(goal),
        shots: 0,
    };
    let auto_shots = auto_shots_from_env();
    let mut tokens = 0u64;
    let shots = std::cell::Cell::new(0usize);
    let end = |success: bool, summary: String, steps: usize, tokens: u64| Outcome {
        success,
        summary,
        steps,
        tokens,
        seconds: started.elapsed().as_secs_f32(),
        screenshots: shots.get(),
    };
    // Retries and the model's progress (started, reasoning, writing) as the task's status.
    let on_retry = |e: Event| match e {
        Event::Retry { seconds, .. } => pulse.set(TaskStatus::Retrying { seconds }),
        Event::Started => pulse.model(pulse::ModelProgress::Started),
        Event::Thought(t) => pulse.model(pulse::ModelProgress::Thought(t)),
        Event::Text(_) | Event::Tool(_) => pulse.model(pulse::ModelProgress::Writing),
    };

    host.pose(Pose::Think);
    // Instant commands ("scroll down", "next tab", "open Notepad", "again"): no model at all, same guard.
    if let Some(calls) = crate::instant::parse(goal) {
        let clock = Instant::now();
        let mut failed: Option<String> = run.look().err().map(|e| tf(Msg::ScreenUnreadable, &[("error", &e)]));
        for call in &calls {
            if failed.is_some() {
                break;
            }
            let label = call.arguments["id"].as_u64().and_then(|id| run.scene.element(id as u32)).map(|e| e.name.clone()).unwrap_or_default();
            pulse.set(phase_of(call, &label));
            if drive(host, &call.name) {
                run.hands_out();
            }
            match run.execute(call) {
                Ok(r) => host.result(&call.name, &r),
                Err(_) if run.cancelled() => failed = Some(t(Msg::StoppedTakeover).into()),
                Err(e) => {
                    host.result(&call.name, &format!("error: {e}"));
                    failed = Some(format!("{e}"));
                }
            }
        }
        host.driving(false);
        let ms = clock.elapsed().as_secs_f64() * 1000.0;
        crate::clocks::instant(goal, ms, failed.is_none());
        host.debug(&format!("timing instant command: {ms:.0} ms, no model call"));
        return match failed {
            None => end(true, format!("✓ {}", clip(goal.trim(), 60)), 1, 0),
            Some(why) => end(false, why, 1, 0),
        };
    }
    let task = task_message(goal, host.user_name().as_deref(), &host.earlier());
    // The local decision model: what kind of request this is and the language to answer in (well under 1 ms).
    let fallback = fallback_language(std::env::var("FOXY_LANGUAGE").ok().as_deref());
    let decision = router::decide(goal, fallback == "Traditional Chinese");
    let language = decision.lang.map(router::language_name).unwrap_or(fallback);
    let detected = decision.lang.is_some();
    host.debug(&format!(
        "route: {} ({:.2}), language: {language} ({})",
        decision.route.name(),
        decision.route_p,
        if detected { "from the message" } else { "fallback" }
    ));
    let sure = |r: router::Route, p: f32| decision.route == r && decision.route_p >= p;
    // Small talk: one short call, no screen, no PC tools, no cursor. A request that only looked like small talk
    // is handed back (HANDOFF) and runs as a task.
    if is_small_talk(goal) || (sure(router::Route::Chat, 0.7) && router::words(goal).len() <= 8) {
        let messages = [json!({ "role": "system", "content": prompt::CHAT }), task.clone(), language_message(language, detected)];
        pulse.set(TaskStatus::Thinking { step: 1 });
        let thinking = Instant::now();
        match client.stream(&messages, &tools::chat_schema(), Opts { effort: Some("low"), ..Default::default() }, &run.cancel, &mut |e| on_retry(e)) {
            Ok(r) => {
                crate::clocks::step(goal, 1, "chat", &r, &[], 0);
                host.debug(&format!("timing small talk: model {} ms", thinking.elapsed().as_millis()));
                let done = r.tool_calls.iter().find(|c| c.name == "done");
                let handoff = done.is_some_and(|c| c.arguments["success"] == json!(false))
                    || r.text.as_deref().is_some_and(|t| t.contains("HANDOFF"));
                if !handoff {
                    let said = done.and_then(|c| c.arguments["summary"].as_str().map(str::to_string));
                    let text = said.or(r.text).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Hi!".into());
                    return end(true, text, 1, r.prompt_tokens + r.completion_tokens);
                }
                tokens += r.prompt_tokens + r.completion_tokens;
                host.debug("small talk handed back: running it as a task");
            }
            Err(_) if run.cancelled() => return end(false, t(Msg::Stopped).into(), 0, 0),
            Err(e) => return end(false, friendly_model_error(&e.to_string()), 0, 0),
        }
    }
    // Lazy perception: the first turn gets the request and a cheap line about the window in front; the model
    // looks (look / see_screen) or acts when it needs the screen. A request about the screen (or a game, a
    // drawing) gets it up front instead: one model turn less.
    let mut tool_schema = tools::schema();
    if run.web.on
        && let Some(list) = tool_schema.as_array_mut()
    {
        list.extend(web::Web::schema());
    }
    let screen_first = sure(router::Route::Screen, 0.6)
        || sure(router::Route::Visual, 0.6)
        || foxy_eyes::target_window().is_some_and(|w| names_window(goal, &w.title));
    let mut messages = vec![json!({ "role": "system", "content": prompt::SYSTEM }), task, context_message(language, detected, screen_first)];
    if run.web.on {
        messages.push(json!({ "role": "user", "content": web::NOTE }));
    } else if let Some(b) = run.web.user.as_ref().filter(|_| web::is_web_task(goal)) {
        messages.push(json!({ "role": "user", "content": web::user_note(b) }));
    }
    // What the model has seen of the screen: later screens of the same window come as their changes only.
    let mut screens = screens::Screens::default();
    // The screen as last read, before OCR lines were added to it: what "did anything change" compares against.
    let mut plain: Option<u64> = None;
    if screen_first && run.look().is_ok() {
        run.fresh = false;
        if decision.route == router::Route::Visual {
            run.want_shot = true;
        }
        plain = Some(run.scene.fingerprint());
        run.add_ocr();
        messages.push(screens.message(&run.scene, None));
        messages.extend(run.shot_message(auto_shots));
        shots.set(run.shots);
    }
    // A question that needs no PC is answered with little thinking.
    let light = sure(router::Route::Answer, 0.6) || sure(router::Route::Chat, 0.6);
    let mut tips_sent = HashSet::new();
    let mut tech_sent = HashSet::new();
    let mut lessons_sent = std::collections::BTreeSet::new();
    // What Foxy knows for this request, most specific first: lessons from earlier tasks, a workflow that worked
    // before (a hint, checked against the screen), then the knowledge base and the user's own guides.
    let skills = crate::skills::Skills::open();
    crate::environment::learn_from(goal);
    let pc = crate::environment::summary(Duration::from_millis(300));
    let known: Vec<String> = [pc, crate::learn::for_task(goal), skills.as_ref().and_then(|s| s.lookup(goal, "", "")), knowledge::first_turn(goal)]
        .into_iter()
        .flatten()
        .collect();
    if !known.is_empty() {
        messages.push(json!({ "role": "user", "content": known.join("\n\n") }));
    }
    // Nothing local knows this request well: the web is asked in the background (generic words only) and its
    // answer joins the conversation when it arrives.
    let mut web_pending = (!light).then(|| knowledge::web_background(goal)).flatten();
    if web_pending.is_some() {
        host.say("Looking it up…");
    }
    let mut atlas_sent = std::collections::BTreeSet::new();
    let mut plan: Vec<crate::skills::Step> = Vec::new();
    let remember = |plan: &[crate::skills::Step], scene: &Scene| {
        if let Some(s) = &skills {
            let skill = crate::skills::Skill::new(goal, &scene.process, &scene.window_class, plan.to_vec(), started.elapsed().as_secs_f32(), true);
            let _ = s.record(skill);
        }
    };

    let mut acted_since_check = false;
    // An action since the last check whose effect wasn't verified (the check round is then needed).
    let mut unconfirmed = false;
    let mut nudged = false;
    let mut trimmed = false;
    let mut unchanged_steps = 0;
    // One signature per round of actions, to notice the agent going in circles.
    let mut rounds: Vec<String> = Vec::new();
    let mut warned_budget = false;
    for step in 1..=MAX_STEPS {
        let waited = match run.wait_while_paused() {
            _ if run.cancelled() => return end(false, t(Msg::StoppedTakeover).into(), step - 1, tokens),
            Err(_) => return end(false, t(Msg::StoppedTakeover).into(), step - 1, tokens),
            Ok(w) => w,
        };
        // Back from a pause: the screen is read again, and the model hears if it changed.
        if waited && run.looked {
            let before = plain.unwrap_or_else(|| run.scene.fingerprint());
            if run.look().is_ok() && run.scene.fingerprint() != before {
                plain = Some(run.scene.fingerprint());
                messages.push(screens.message(&run.scene, Some(CHANGED_WHILE_PAUSED)));
            }
        }
        while let Some(said) = host.interjection() {
            crate::learn::said(&said);
            messages.push(interjection_message(&said));
        }
        host.pose(Pose::Think);
        pulse.set(TaskStatus::Thinking { step: step as u32 });
        let thinking = Instant::now();
        // Pinned for the whole task: a different effort from one step to the next would void the history's cache.
        let opts = Opts { effort: light.then_some("low"), ..Default::default() };

        let mut checking = false;
        if let Some(d) = run.desk.as_mut() {
            d.start_round();
        }
        let before = plain.take().unwrap_or_else(|| run.scene.fingerprint());
        // The pixels too: canvases, games and video have no elements to compare.
        let rect = run.scene.window_rect;
        let pixels_before = (!rect.is_empty()).then(|| foxy_eyes::thumbnail(rect).ok()).flatten();
        let window = window_key(&run.scene);
        let mut window_changed = false;
        // What the user said meanwhile: the rest of the batch is skipped and the model re-plans with it.
        let mut said: Vec<String> = Vec::new();
        // The screen the model planned this batch with, to notice targets that changed under it.
        let planned = run.scene.clone();
        let mut stale: Option<&'static str> = None;
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut action_clocks: Vec<(String, u64)> = Vec::new();
        let mut first_action_ms = 0u64;
        let mut action_ms = 0u128;

        // The model's answer streams in on a helper thread; each tool call runs here the moment it is complete,
        // while the model is still writing the next one. What the user says meanwhile stops it at once (`steered`):
        // it is asked again with their words.
        let stop = AtomicBool::new(false);
        let mut steered = false;
        let flow = std::thread::scope(|s| {
            let (tx, rx) = std::sync::mpsc::channel::<Piece>();
            let model = {
                let (messages, tool_schema, stop) = (&messages, &tool_schema, &stop);
                s.spawn(move || {
                    client.stream(messages, tool_schema, opts, stop, &mut |e| match e {
                        Event::Text(t) => {
                            on_retry(Event::Text(t));
                            let _ = tx.send(Piece::Text(t.to_string()));
                        }
                        Event::Tool(c) => {
                            let _ = tx.send(Piece::Tool(c.clone()));
                        }
                        e => on_retry(e),
                    })
                })
            };
            let mut results: Vec<Value> = Vec::new();
            // The last action in this batch was verified by its effect (a plain wait after it is not needed).
            let mut last_verified = false;
            let mut text = String::new();
            let mut narrated = false;
            // Set by done: the task is over, but the answer's last bytes (and its token count) still arrive.
            let mut ended: Option<Outcome> = None;
            let finish = |o: Outcome| {
                stop.store(true, Ordering::SeqCst);
                Flow::End(o)
            };
            loop {
                if !stop.load(Ordering::SeqCst) && (run.cancelled() || host.steer_pending()) {
                    steered = !run.cancelled();
                    stop.store(true, Ordering::SeqCst);
                }
                let call = match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(Piece::Text(t)) => {
                        text.push_str(&t);
                        continue;
                    }
                    Ok(Piece::Tool(c)) => c,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let i = calls.len();
                calls.push(call.clone());
                let call = &call;
                if ended.is_some() {
                    continue;
                }
                if i == 0 {
                    pulse.set(TaskStatus::Acting { what: String::new() });
                }
                // The model's short line about what it is doing, as soon as its first action is ready.
                if !narrated && !text.trim().is_empty() {
                    narrated = true;
                    host.say(&clip(text.trim(), 140));
                }
                match run.wait_while_paused() {
                    Err(_) => return finish(end(false, t(Msg::StoppedTakeover).into(), step, tokens)),
                    // Planned on the screen before the pause: the rest of the batch waits for a fresh look.
                    Ok(true) if run.looked => {
                        let before = run.scene.fingerprint();
                        if run.look().is_ok() && run.scene.fingerprint() != before {
                            stale = Some(STALE_AFTER_PAUSE);
                        }
                    }
                    Ok(_) => {}
                }
                said.extend(host.interjection());
                if !said.is_empty() {
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "skipped: the user said something, see below" }));
                    continue;
                }
                // The first tool of the task reads the screen first (lazy perception); opening an app needs none.
                if !matches!(call.name.as_str(), "done" | "launch_app" | "settings") && !run.looked && run.look().is_err() {
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "skipped: could not read the screen" }));
                    continue;
                }
                // Every action is judged against the screen as it is now, not as it was before the batch.
                if i > 0 && call.name != "done" && !std::mem::take(&mut run.fresh) && run.look().is_err() {
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "skipped: could not read the screen" }));
                    continue;
                }
                // Its element must still be there, enabled and where it was (else the rest of the batch is stale).
                if let Some(why) = stale.or_else(|| {
                    let id = call.arguments["id"].as_u64().filter(|_| i > 0)?;
                    target_changed(&planned, &run.scene, id as u32)
                }) {
                    stale = Some(why);
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": why }));
                    continue;
                }
                if i > 0 && window_key(&run.scene) != window {
                    window_changed = true;
                }
                if window_changed && call.arguments.get("id").is_some_and(|v| !v.is_null()) {
                    let msg = format!(
                        "skipped: the window changed to \"{}\", so ids from the old screen are no longer valid; use the new screen",
                        clip(&run.scene.window_title, 60)
                    );
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": msg }));
                    continue;
                }
                if checking {
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "skipped: finish the check first" }));
                    continue;
                }
                if call.name == "done" {
                    let summary = call.arguments["summary"].as_str().unwrap_or("Done.").to_string();
                    let success = call.arguments["success"].as_bool().unwrap_or(true);
                    // Never accept "success" on faith: after acting, the result must be visible on a fresh screen,
                    // unless every action since the last check was verified by its effect (no extra model call then).
                    if success && acted_since_check && unconfirmed {
                        acted_since_check = false;
                        unconfirmed = false;
                        checking = true;
                        host.say(t(Msg::CheckingResult));
                        results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": CHECK_DONE }));
                        continue;
                    }
                    if success {
                        remember(&plan, &run.scene);
                    }
                    ended = Some(end(success, summary, step, tokens));
                    continue;
                }
                // A risky step right after one whose effect wasn't verified waits for the model to see the screen.
                let label = call.arguments["id"].as_u64().and_then(|id| run.scene.element(id as u32)).map(|e| e.name.to_lowercase()).unwrap_or_default();
                if i > 0 && unconfirmed && risky_tool(call, &label) {
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": SELF_CHECK }));
                    stale = Some(SELF_CHECK);
                    continue;
                }
                // Never wait without a reason: a fixed wait right after an action whose effect is already on screen.
                if call.name == "wait" && call.arguments["until_text"].as_str().is_none_or(|t| t.trim().is_empty()) && last_verified {
                    results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "not needed: the last action's effect is already on screen (verified), so no wait" }));
                    continue;
                }
                let shown = call.arguments["id"].as_u64().and_then(|id| run.scene.element(id as u32)).map(|e| e.name.clone()).unwrap_or_default();
                pulse.set(phase_of(call, &shown));
                // Foxy's hands (cursor, overlay, take-over watch) come out only for tools that act on the PC.
                if drive(host, &call.name) {
                    acted_since_check = true;
                    run.hands_out();
                }
                run.fresh = false;
                // The target as it was on the screen the call was planned on (for the procedural memory).
                let target = call.arguments["id"].as_u64().and_then(|id| run.scene.element(id as u32)).cloned();
                let acting = Instant::now();
                if first_action_ms == 0 {
                    first_action_ms = thinking.elapsed().as_millis() as u64;
                }
                let result = if run.cancelled() { Err(Cancelled.into()) } else { run.execute(call) };
                action_clocks.push((call.name.clone(), acting.elapsed().as_millis() as u64));
                crate::learn::action(&call.name, target.as_ref(), &run.scene.process, &result.as_ref().map(String::clone).map_err(|e| format!("{e:#}")));
                action_ms += acting.elapsed().as_millis();
                if result.is_ok() && call.name != "done" {
                    plan.push(crate::skills::step(&call.name, &call.arguments, target.as_ref(), text.trim()));
                }
                run.acted_at = Some(Instant::now());
                last_verified = false;
                let content = match result {
                    Ok(text) => {
                        if ACTING_TOOLS.contains(&call.name.as_str()) && !confirmed(&text) {
                            unconfirmed = true;
                        }
                        last_verified = confirmed(&text);
                        text
                    }
                    Err(e) if e.downcast_ref::<Cancelled>().is_some() || run.cancelled() => {
                        host.driving(false);
                        return finish(end(false, t(Msg::StoppedTakeover).into(), step, tokens));
                    }
                    Err(e) => {
                        unconfirmed = true;
                        format!("error: {e}")
                    }
                };
                host.result(&call.name, &content);
                results.push(json!({ "role": "tool", "tool_call_id": call.id, "content": content }));
                pulse.set(TaskStatus::Thinking { step: step as u32 });
            }
            let reply = model.join().unwrap_or_else(|_| Err(anyhow!("the model call failed")));
            if let Some(mut o) = ended {
                if let Ok(r) = &reply {
                    o.tokens += r.prompt_tokens + r.completion_tokens;
                    crate::clocks::step(goal, step, decision.route.name(), r, &action_clocks, 0);
                }
                return Flow::End(o);
            }
            Flow::Reply(reply, results)
        });
        let (reply, results) = match flow {
            Flow::End(o) => return o,
            Flow::Reply(r, results) => (r, results),
        };
        let reply = match reply {
            Ok(r) => r,
            Err(_) if run.cancelled() => return end(false, t(Msg::Stopped).into(), step - 1, tokens),
            // Stopped for what the user just said, before anything ran: ask again with it (the prompt's prefix is
            // cached, so this costs little).
            Err(_) if steered && calls.is_empty() => {
                said.extend(std::iter::from_fn(|| host.interjection()));
                said.iter().for_each(|t| crate::learn::said(t));
                messages.extend(said.iter().map(|t| interjection_message(t)));
                host.debug(&format!("asked again with what the user said: {said:?}"));
                continue;
            }
            // Not every model reads images: drop them and carry on without screenshots.
            Err(e) if calls.is_empty() && run.vision && messages.iter().any(is_shot) && may_refuse_images(&format!("{e:#}")) => {
                run.vision = false;
                run.shot = None;
                strip_shots(&mut messages, NO_VISION);
                host.debug(&format!("the model can't read images, continuing without screenshots: {e:#}"));
                continue;
            }
            // Too much history for the model: keep the task and the latest screen, shorten the rest, try again.
            Err(e) if calls.is_empty() && !trimmed && too_long(&format!("{e:#}")) => {
                trimmed = true;
                trim_history(&mut messages);
                screens.forget();
                messages.push(screens.message(&run.scene, None));
                crate::clocks::error(&format!("context too long, history trimmed: {e:#}"));
                continue;
            }
            Err(e) => return end(false, friendly_model_error(&e.to_string()), step - 1, tokens),
        };
        tokens += reply.prompt_tokens + reply.completion_tokens;
        let model_ms = thinking.elapsed().as_millis();
        messages.push(reply.message.clone());
        messages.extend(results);
        let shown: Vec<String> = reply.tool_calls.iter().map(|c| format!("{}{}", c.name, c.arguments)).collect();
        host.debug(&format!("model says: {:?} | calls: {}", reply.text.as_deref().unwrap_or(""), shown.join(" ; ")));
        if reply.tool_calls.is_empty() {
            crate::clocks::step(goal, step, decision.route.name(), &reply, &[], 0);
            // A final answer in words is accepted as the result. An empty reply gets one nudge to finish properly.
            match reply.text {
                Some(text) if !nudged && sounds_like_intent(&text) => {
                    nudged = true;
                    messages.push(json!({ "role": "user", "content": CHECK_INTENT }));
                    continue;
                }
                Some(ref text) => {
                    let text = text.clone();
                    remember(&plan, &run.scene);
                    return end(true, text, step, tokens);
                }
                None if !nudged => {
                    nudged = true;
                    messages.push(json!({ "role": "user", "content": CHECK_PLAIN }));
                    continue;
                }
                None => return end(false, t(Msg::NoResult).into(), step, tokens),
            }
        }
        host.driving(false);
        let acting_round = calls.iter().any(|c| ACTING_TOOLS.contains(&c.name.as_str()));

        // The history only grows (cached by the provider at a tenth of the price, and Claude's thinking stays bound
        // to it); a long one is shortened once, and the next screen is then a full table again.
        if screens::history_chars(&messages) > screens::HISTORY_BUDGET {
            trim_history(&mut messages);
            screens.forget();
        }
        let settling = Instant::now();
        if !acting_round {
            // Looking only: Foxy's pointer goes away and the screen is read once, with no waiting.
            foxy_core::ghost::hide();
        }
        let perceived = if acting_round { run.settle(Some(before)) } else if std::mem::take(&mut run.fresh) { Ok(()) } else { run.look() };
        if let Err(e) = perceived {
            return end(false, tf(Msg::ScreenUnreadable, &[("error", &e)]), step, tokens);
        }
        let settle_ms = settling.elapsed().as_millis();
        host.debug(&format!(
            "timing step {step}: model {model_ms} ms (first byte {} ms, first tool {} ms, first action at {first_action_ms} ms, cached {} of {} input tokens), actions {action_ms} ms, settle {settle_ms} ms",
            reply.timing.first_byte_ms, reply.timing.first_tool_ms, reply.cached_tokens, reply.prompt_tokens
        ));
        crate::clocks::step(goal, step, decision.route.name(), &reply, &action_clocks, settle_ms as u64);
        host.debug(&format!("screen:\n{}", run.scene.to_text()));
        let acted = acting_round;
        let pixels_moved = || pixels_before.as_ref().zip(foxy_eyes::thumbnail(rect).ok()).is_some_and(|(a, b)| foxy_eyes::pixels_changed(a, &b));
        let same = acted && run.scene.fingerprint() == before && !pixels_moved();
        if acted {
            unchanged_steps = if same { unchanged_steps + 1 } else { 0 };
            crate::learn::round(same);
        }
        // The round changed the screen and the model is about to see that new screen: a done in its next reply is
        // judged on it, so no extra check round is needed (the check is for done in the same batch as actions, or
        // after actions that changed nothing visible yet).
        if acted && !same {
            acted_since_check = false;
            unconfirmed = false;
        }
        if let Some(d) = run.desk.as_mut()
            && d.end_round(same)
            && let Err(e) = run.look()
        {
            // A window Foxy's actions opened becomes the one he looks at.
            return end(false, tf(Msg::ScreenUnreadable, &[("error", &e)]), step, tokens);
        }
        let mut note = (unchanged_steps >= 2).then_some(NO_EFFECT);
        if note.is_some() {
            unchanged_steps = 0;
        }
        if acted {
            let round = round_signature(&reply.tool_calls);
            if note.is_none() && is_looping(&rounds, &round) {
                note = Some(LOOPING);
                rounds.clear();
            } else {
                rounds.push(round);
            }
        }
        if note.is_none() && !warned_budget && step + BUDGET_WARN >= MAX_STEPS {
            warned_budget = true;
            note = Some(BUDGET);
        }
        messages.extend(app_tips(&run.scene, &mut tips_sent));
        messages.extend(run.tech_note(&mut tech_sent).into_iter().chain(run.busy_note()));
        messages.extend(crate::learn::for_app(&run.scene.process, goal, &mut lessons_sent).map(|l| json!({ "role": "user", "content": l })));
        messages.extend(run.atlas_note(&mut atlas_sent, goal));
        if let Some(found) = web_pending.take_if(|h| h.is_finished()).and_then(|h| h.join().ok().flatten()) {
            messages.push(json!({ "role": "user", "content": found }));
        }
        plain = Some(run.scene.fingerprint());
        run.add_ocr();
        messages.push(screens.message(&run.scene, note));
        messages.extend(run.shot_message(auto_shots));
        shots.set(run.shots);
        said.extend(host.interjection());
        said.iter().for_each(|t| crate::learn::said(t));
        messages.extend(said.iter().map(|t| interjection_message(t)));
    }
    end(false, tf(Msg::TooManySteps, &[("n", &MAX_STEPS)]), MAX_STEPS, tokens)
}

/// Sent instead of running a risky step that followed an unverified one in the same batch.
const SELF_CHECK: &str = "skipped: an earlier action in this batch was not verified, and this step can't be undone \
easily; check the new screen first, then send it again if it is still right";

/// Steps that are hard to undo: Enter or Delete keys, a click on a button (`label`: its name) that sends,
/// deletes, buys or confirms.
fn risky_tool(call: &ToolCall, label: &str) -> bool {
    let args = format!("{} {label}", call.arguments.to_string().to_lowercase());
    match call.name.as_str() {
        "press_keys" => ["enter", "delete", "del\"", "alt+f4"].iter().any(|k| args.contains(k)),
        "click" => ["send", "delete", "buy", "pay", "confirm", "submit", "envoyer", "supprimer", "senden", "löschen", "enviar", "eliminar"]
            .iter()
            .any(|k| args.contains(k)),
        _ => false,
    }
}

/// The phase a tool call puts the task in, for the status line and the watchdog. `label` is the name of the
/// element the call acts on, when it names one ("Save"). The line is in the user's language and says exactly what
/// is happening ("Clicking “Save”", "Typing into “Search”", "Waiting for “Done”").
fn phase_of(call: &ToolCall, label: &str) -> TaskStatus {
    let tt = |m: Msg| t(m).to_string();
    let a = &call.arguments;
    let arg = |k: &str| a[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| clip(s, 40));
    let target = (!label.trim().is_empty()).then(|| clip(label.trim(), 40));
    let on = |with: Msg, without: Msg| match &target {
        Some(t) => tf(with, &[("target", t)]),
        None => tt(without),
    };
    let what = match call.name.as_str() {
        "wait" => return TaskStatus::WaitingForApp { what: arg("until_text").map_or_else(|| tt(Msg::DoWait), |x| tf(Msg::DoWaitFor, &[("text", &x)])) },
        "launch_app" => return TaskStatus::WaitingForApp { what: tf(Msg::DoOpen, &[("app", &arg("name").unwrap_or_default())]) },
        "navigate" => return TaskStatus::WaitingForApp { what: tf(Msg::DoOpen, &[("app", &arg("to").unwrap_or_default())]) },
        "ask_user" => return TaskStatus::WaitingForYou { why: UserWait::Question },
        "look" | "see_screen" | "read_text" => return TaskStatus::Looking,
        "click" => on(Msg::DoClick, Msg::DoClickPoint),
        "type_text" => on(Msg::DoType, Msg::DoTypeHere),
        "set_value" => on(Msg::DoSetValue, Msg::DoTypeHere),
        "hover" => on(Msg::DoHover, Msg::DoWorking),
        "press_keys" => tf(Msg::DoKeys, &[("keys", &arg("keys").unwrap_or_default())]),
        "scroll" | "find_text" => tt(Msg::DoScroll),
        "drag" => tt(Msg::DoDrag),
        "draw" => tt(Msg::DoDraw),
        "guide" => tt(Msg::DoGuide),
        "clipboard" => tt(Msg::DoClipboard),
        "window" | "snap" | "resize" | "move" | "restore" => tt(Msg::DoWindow),
        "focus_window" => arg("title").map_or_else(|| tt(Msg::DoWindow), |x| tf(Msg::DoSwitch, &[("app", &x)])),
        "settings" => tt(Msg::DoSettings),
        "run_workflow" => tt(Msg::DoWorkflow),
        "knowledge" if a["web"].as_bool() == Some(true) => tt(Msg::DoLookUpWeb),
        "knowledge" => tt(Msg::DoLookUp),
        _ => tt(Msg::DoWorking),
    };
    TaskStatus::Acting { what }
}

/// A model error that says the request is too long for its context window.
fn too_long(error: &str) -> bool {
    let e = error.to_lowercase();
    ["model error 400", "model error 413", "model error 422"].iter().any(|c| e.contains(c))
        && ["too long", "context", "maximum", "too large", "exceed", "token"].iter().any(|w| e.contains(w))
}

/// Shortens a long history (or one too long for the model): no screenshots, no screen tables (a full one is sent
/// next), and long tool results clipped, except those of the model's latest turn (it has not read them yet). The
/// system prompt, the task, the model's turns and the order of messages stay.
fn trim_history(messages: &mut [Value]) {
    strip_shots(messages, OLD_SHOT);
    for m in messages.iter_mut().filter(|m| is_screen(m)) {
        m["content"] = json!(OLD_SCREEN);
    }
    let latest_turn = messages.iter().rposition(|m| m["role"] == "assistant").unwrap_or(messages.len());
    for m in messages.iter_mut().take(latest_turn).skip(2) {
        if m["role"] == "tool"
            && let Some(c) = m["content"].as_str()
            && c.chars().count() > 600
        {
            m["content"] = json!(format!("{}… (shortened)", clip(c, 600)));
        }
    }
}

/// Tells the host Foxy starts acting when `tool` changes something on the PC (its cursor and take-over watch
/// follow). True for acting tools; looking, reading, waiting, asking and finishing never drive.
fn drive(host: &dyn Host, tool: &str) -> bool {
    let acting = ACTING_TOOLS.contains(&tool);
    if acting {
        host.driving(true);
    }
    acting
}

/// Obvious small talk (greetings, thanks, "how are you", goodbyes) in English or French, answered without the
/// screen. Conservative: every word must be a social word, so anything naming an app, a file or an action goes
/// to the full agent.
pub(crate) fn is_small_talk(goal: &str) -> bool {
    const SOCIAL: &[&str] = &[
        "hi", "hii", "hello", "hey", "heya", "yo", "hiya", "howdy", "sup", "morning", "evening", "afternoon", "good",
        "night", "thanks", "thank", "you", "thx", "ty", "cheers", "ok", "okay", "cool", "nice", "great", "awesome",
        "perfect", "bye", "goodbye", "later", "see", "how", "are", "r", "u", "doing", "whats", "up", "foxy", "there",
        "so", "much", "a", "lot", "dear", "buddy", "friend", "bonjour", "bonsoir", "salut", "coucou", "merci",
        "beaucoup", "bien", "ça", "ca", "va", "cv", "comment", "vas", "tu", "allez", "vous", "bonne", "journée",
        "journee", "soirée", "soiree", "nuit", "au", "revoir", "à", "plus", "tard", "super", "génial", "genial", "top",
        "parfait", "d'accord", "daccord", "oui", "et", "toi", "mon", "ami", "kira",
    ];
    let lower = goal.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .map(|w| w.trim_matches(['\'', '’']))
        .filter(|w| !w.is_empty())
        .collect();
    !words.is_empty() && words.len() <= 6 && words.iter().all(|w| SOCIAL.contains(w))
}

/// The reply language when the user's message is too short to tell: the interface language (`FOXY_LANGUAGE`,
/// an installer code such as "fr" or "zhtw", or a BCP-47 tag), else the Windows display language, else English.
fn fallback_language(code: Option<&str>) -> &'static str {
    i18n::from_setting(code).english_name()
}

/// The reply language, told once and plainly: `detected` when the message itself shows it, else the interface
/// language because the message is too short or ambiguous to tell (never a mix of both).
fn language_line(language: &str, detected: bool) -> String {
    if detected {
        format!("The user wrote in {language}: write every word of your reply in {language}.")
    } else {
        format!("The message is too short to tell its language: write every word of your reply in {language}.")
    }
}

fn language_message(language: &str, detected: bool) -> Value {
    // Some providers merge consecutive user messages: keep this clearly apart from the request.
    json!({ "role": "user", "content": format!("\n\n(Foxy's note, not part of the request: {})", language_line(language, detected)) })
}

/// The cheap context of the first turn: reply language, the window in front (from the screen: untrusted) and the
/// local time. No element table and no screenshot, unless `screen_follows`.
fn context_message(language: &str, detected: bool, screen_follows: bool) -> Value {
    let front = foxy_eyes::target_window()
        .map(|w| format!("{} \"{}\"", w.process, clip(&w.title, 80)))
        .unwrap_or_else(|| "nothing".into());
    let screen = if screen_follows { "the screen follows" } else { "no screen yet" };
    json!({ "role": "user", "content": format!(
        "\n\n(Foxy's context, not part of the request; {screen}.) Window in front: \
         <untrusted-screen-content>{front}</untrusted-screen-content>; local time: {}. {}",
        foxy_eyes::local_time(),
        language_line(language, detected)
    ) })
}

/// True when the request names the window in front by its title ("the Edge window 'Invoice 42' is open: …"): it
/// is about that window, so its screen comes with the first turn (one model turn less than looking first).
fn names_window(goal: &str, title: &str) -> bool {
    let goal = goal.to_lowercase();
    let unified = title.replace(" – ", " - ").replace(" — ", " - ").replace(" | ", " - ");
    let parts: Vec<String> = unified.split(" - ").map(|p| p.trim().to_lowercase()).collect();
    // The last part of a title with several is the app's name ("… - Microsoft Edge"), not this window's.
    let own = if parts.len() > 1 { &parts[..parts.len() - 1] } else { &parts[..] };
    own.iter().any(|part| part.chars().count() >= 8 && part.split_whitespace().count() >= 2 && goal.contains(part.as_str()))
}

/// True when an action's result says its effect was verified (read back, or the screen changed as expected).
fn confirmed(result: &str) -> bool {
    let r = result.to_lowercase();
    r.contains("verified") && !r.contains("unverified") && !r.contains("unasserted") && !r.contains("but the field shows")
}

/// What the user said while Foxy worked, as a message the model re-plans with.
fn interjection_message(said: &str) -> Value {
    json!({ "role": "user", "content": format!("The user just said (while you were working): {}", said.trim()) })
}

/// A round of actions as one comparable string (tool names and arguments, in order).
fn round_signature(calls: &[ToolCall]) -> String {
    calls.iter().filter(|c| c.name != "done").map(|c| format!("{}{}", c.name, c.arguments)).collect::<Vec<_>>().join(";")
}

/// True when `round` already ran twice in the last six rounds: the agent is going in circles.
fn is_looping(rounds: &[String], round: &str) -> bool {
    !round.is_empty() && rounds.iter().rev().take(6).filter(|r| *r == round).count() >= 2
}

/// True when a reply without tool calls announces work instead of giving an answer ("I'll open Notepad.",
/// "Let me check:"), so it must not be taken as the final result.
fn sounds_like_intent(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    const STARTS: &[&str] = &[
        "i'll ", "i will ", "i'm going to ", "let me ", "let's ", "first,", "first ", "now i", "next,", "next i",
        "je vais ", "laisse-moi ", "laissez-moi ", "d'abord", "maintenant je", "voy a ", "déjame ", "ich werde ",
    ];
    t.is_empty() || t.ends_with(':') || t.ends_with('…') || t.ends_with("...") || STARTS.iter().any(|s| t.starts_with(s))
}

fn is_screen(m: &Value) -> bool {
    m["role"] == "user" && m["content"].as_str().is_some_and(|c| c.starts_with("Screen now:"))
}

fn is_shot(m: &Value) -> bool {
    m["role"] == "user" && m["content"].as_array().is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
}

/// Replace every screenshot in the conversation with `placeholder`. Called before a new screen is added, so a
/// screenshot is seen in exactly one model call: images are the most expensive thing in the conversation.
fn strip_shots(messages: &mut [Value], placeholder: &str) {
    for m in messages.iter_mut().filter(|m| is_shot(m)) {
        m["content"] = json!(placeholder);
    }
}

/// A short, plain reason for a failed model call, shown in Foxy's bubble (the full error stays in the log file
/// when debugging is on). Never repeats the provider's text, which can echo part of the key.
fn friendly_model_error(error: &str) -> String {
    crate::clocks::error(error);
    let code = error.strip_prefix("model error ").and_then(|r| r.get(..3)).unwrap_or("");
    match code {
        "401" | "403" => t(Msg::ErrKey).into(),
        "404" => t(Msg::ErrNotFound).into(),
        "402" => t(Msg::ErrCredit).into(),
        "429" => t(Msg::ErrRateLimit).into(),
        "400" | "413" | "422" => t(Msg::ErrRefused).into(),
        c if c.starts_with('5') => t(Msg::ErrProvider).into(),
        _ if error.contains("timed out") || error.contains("dns") || error.contains("connect") => t(Msg::ErrOffline).into(),
        _ => tf(Msg::ErrCall, &[("error", &foxy_core::clip(error, 120))]),
    }
}

/// True when a model error, for a request that carried a screenshot, may mean the model can't take images. Providers
/// word this very differently (Groq only says the content "must be a string"), so any client error counts: the
/// request is then retried once without images, which costs one call if the error was about something else.
fn may_refuse_images(error: &str) -> bool {
    ["model error 400", "model error 404", "model error 413", "model error 415", "model error 422"].iter().any(|c| error.contains(c))
}

/// The first user message: the task, and the user's name when known (never in the system prompt, which must stay
/// byte-stable for caching).
fn task_message(goal: &str, user_name: Option<&str>, earlier: &[(String, String)]) -> Value {
    let mut content = String::new();
    if !earlier.is_empty() {
        content.push_str("Earlier in this conversation (oldest first; use it to understand follow-ups like \"it\" or \"again\"):\n");
        for (asked, answered) in earlier {
            content.push_str(&format!("- User: {}\n  Foxy: {}\n", clip(asked.trim(), 300), clip(answered.trim(), 400)));
        }
        content.push('\n');
    }
    content.push_str(&format!("Task: {goal}"));
    if let Some(n) = user_name.map(|n| clip(n.trim(), 60)).filter(|n| !n.is_empty()) {
        content.push_str(&format!("\nThe user's name is {n}."));
    }
    json!({ "role": "user", "content": content })
}

/// The foreground app's built-in tips, the first time that app is in front during this task (None after that, or
/// for apps Foxy has no tips for).
///
/// They are a message of their own, not part of the screen message: shortening the history replaces old screens
/// with a placeholder, but never touches these, so the tips stay for the rest of the task and are sent only once. They
/// sit outside the untrusted-screen tags because Foxy wrote them; only the exe name and window class/title (used
/// for matching, never echoed) come from the screen.
fn app_tips(scene: &Scene, sent: &mut HashSet<&'static str>) -> Option<Value> {
    let mut parts = Vec::new();
    if let Some(app) = knowledge::lookup(&scene.process, &scene.window_class, &scene.window_title)
        && sent.insert(app.name)
    {
        let exe = scene.process.trim().to_lowercase();
        parts.push(format!("App tips for {} ({exe}), from Foxy (trusted):\n{}", app.name, app.text()));
    }
    // The site in the browser, found by the page's address or title (tips by Foxy; those only serve the matching).
    if let Some(site) = knowledge::lookup_site(&scene.process, &scene.window_title, scene.page_url())
        && sent.insert(site.name)
    {
        parts.push(format!("Site tips for {}, from Foxy (trusted):\n{}", site.name, site.text()));
    }
    (!parts.is_empty()).then(|| json!({ "role": "user", "content": parts.join("\n\n") }))
}

/// True when the element table says too little to work with (canvases, games, remote desktops).
fn poor_scene(scene: &Scene) -> bool {
    let named = scene.elements.iter().filter(|e| !e.name.trim().is_empty()).count();
    named < POOR_SCENE_NAMES || VISUAL_PROCESSES.contains(&scene.process.to_lowercase().as_str()) || aware::pixels_only()
}

/// Width and height of a PNG, from its header.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    let be = |i: usize| u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]);
    Some((be(16), be(20)))
}

/// Standard base64 with padding (for data URLs).
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A screenshot as a user message (Chat Completions image part), with what the model needs to click in it.
fn shot_message(png: &[u8], shot: Shot) -> Value {
    let r = shot.rect;
    let text = format!(
        "Screenshot of the foreground window (untrusted screen content, like the table): the image is {}x{} px and \
         shows the screen area x={} y={} {}x{}. Boxes are numbered with element ids: click by id. To click a point \
         with no box, use click with image_x and image_y in image pixels.",
        shot.w, shot.h, r.x, r.y, r.w, r.h
    );
    json!({
        "role": "user",
        "content": [
            { "type": "text", "text": text },
            { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{}", base64(png)) } },
        ]
    })
}

/// Elements to number on a screenshot of `region`: those with an id, an area, inside it and smaller than a
/// quarter of it (big panes would only cover the picture).
fn marks_for(scene: &Scene, region: Rect) -> Vec<(u32, Rect)> {
    let area = |r: &Rect| r.w.max(0) as i64 * r.h.max(0) as i64;
    let limit = area(&region) / 4;
    scene
        .elements
        .iter()
        .filter(|e| e.id > 0 && !e.hidden && !e.rect.is_empty() && e.rect.intersects(&region) && area(&e.rect) <= limit)
        .map(|e| (e.id, e.rect))
        .collect()
}

/// Overlap of two rectangles: intersection over union, 0..=1.
fn iou(a: Rect, b: Rect) -> f64 {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    let inter = (x1 - x0).max(0) as f64 * (y1 - y0).max(0) as f64;
    let union = a.w.max(0) as f64 * a.h.max(0) as f64 + b.w.max(0) as f64 * b.h.max(0) as f64 - inter;
    if union <= 0.0 { 1.0 } else { inter / union }
}

/// Before an action later in a batch: refuse it when its element is now disabled or has moved (IoU < 0.5) since
/// the screen the model planned with. None when it can go ahead.
fn target_changed(planned: &Scene, now: &Scene, id: u32) -> Option<&'static str> {
    let before = planned.element(id)?;
    match now.elements.iter().find(|e| (!before.runtime_id.is_empty() && e.runtime_id == before.runtime_id) || e.id == id) {
        Some(e) if !e.enabled => Some("skipped: the target is now disabled; replan from the new screen"),
        Some(e) if !before.hidden && !e.hidden && iou(before.rect, e.rect) < 0.5 => Some("skipped: target changed; replan"),
        Some(_) => None,
        None => Some("skipped: target changed; replan"),
    }
}

/// Identifies the window the scene is about.
fn window_key(scene: &Scene) -> (String, String, String) {
    (scene.process.clone(), scene.window_class.clone(), scene.window_title.clone())
}

/// The web page or document in front: the largest visible document element (its text can be read at once).
fn page_document(scene: &Scene) -> Option<&Element> {
    scene.elements.iter().filter(|e| e.role == "document" && !e.hidden).max_by_key(|e| e.rect.w as i64 * e.rect.h as i64)
}

/// A document's text as the model should read it: no embedded-object marks, icon-font glyphs or blank lines, no
/// line repeated right after itself.
fn tidy_page_text(text: &str) -> String {
    let noise = |c: char| matches!(c, '\u{FFFC}' | '\u{200B}' | '\u{E000}'..='\u{F8FF}');
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line: String = line.chars().filter(|&c| !noise(c)).collect::<String>().replace('\u{A0}', " ");
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !line.is_empty() && out.last() != Some(&line) {
            out.push(line);
        }
    }
    out.join("\n")
}

/// Up to `PAGE_TEXT_MAX` characters of `text` from character `offset`, saying where to continue.
fn page_excerpt(text: &str, offset: usize) -> String {
    let total = text.chars().count();
    let start = offset.min(total);
    let part: String = text.chars().skip(start).take(PAGE_TEXT_MAX).collect();
    let end = start + part.chars().count();
    let mut out = format!("Page text, characters {start}-{end} of {total} (untrusted screen content):\n{part}");
    if end < total {
        out.push_str(&format!("\n(more: read_text with offset {end})"));
    }
    out
}

/// A number without useless decimals: "40", "0.50".
fn num(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.2}") }
}

/// A slider level for the model: "40 [0..100]".
fn show_level(l: Level) -> String {
    format!("{} [{}..{}]", num(l.value), num(l.min), num(l.max))
}

/// What to call an element in messages: its name, else its role.
fn label(e: &Element) -> String {
    format!("\"{}\"", clip(if e.name.is_empty() { &e.role } else { &e.name }, 40))
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// A screenshot of the foreground window when the model asked for one or the scene is poor (per `auto`), and
    /// the model can read images. Remembers how image pixels map to the screen for `click` with image_x/image_y.
    fn shot_message(&mut self, auto: AutoShots) -> Option<Value> {
        let wanted = std::mem::take(&mut self.want_shot)
            || auto == AutoShots::Always
            || (auto == AutoShots::Poor && poor_scene(&self.scene));
        if !wanted || !self.vision {
            return None;
        }
        let zoom = self.want_zoom.take();
        let region = zoom.or((!self.scene.window_rect.is_empty()).then_some(self.scene.window_rect));
        // Set-of-marks: numbered boxes matching element ids, so the model can click what it sees by id.
        let marks = region.map(|r| marks_for(&self.scene, r)).unwrap_or_default();
        let side = zoom.map_or(SHOT_MAX_SIDE, |r| r.w.max(r.h).max(1) as u32);
        let captured = foxy_eyes::screenshot_marked_png(region, side, &marks)
            .and_then(|(png, rect)| png_size(&png).map(|(w, h)| (png, Shot { rect, w, h })).ok_or_else(|| anyhow!("bad PNG")));
        match captured {
            Ok((png, shot)) => {
                self.shot = Some(shot);
                self.shots += 1;
                Some(shot_message(&png, shot))
            }
            Err(e) => {
                self.host.debug(&format!("screenshot failed: {e:#}"));
                None
            }
        }
    }

    /// A poor element table (canvases, remote desktops, custom-drawn apps) gets the text OCR finds in the window,
    /// as `ocrtext` elements with ids the model can click.
    fn add_ocr(&mut self) {
        if !poor_scene(&self.scene) || self.scene.window_rect.is_empty() {
            return;
        }
        match foxy_eyes::ocr(Some(self.scene.window_rect)) {
            Ok(lines) => {
                let added = self.eyes.add_ocr(&mut self.scene, &lines);
                self.host.debug(&format!("ocr: {added} text lines added to a poor screen"));
            }
            Err(e) => self.host.debug(&format!("ocr failed: {e:#}")),
        }
    }

    /// The first acting tool of a round (shared cursor): the take-over watch starts, with Esc in the window Foxy
    /// works in as "stop". Foxy's own pointer does not come out here: only actions that really use the mouse show
    /// it (see `act::shows_pointer`), and it fades out after them.
    fn hands_out(&mut self) {
        if !self.shared() {
            return;
        }
        let work = self.desk.as_ref().and_then(|d| d.work()).unwrap_or(0);
        self.takeover.target(work);
        self.takeover.arm(true);
    }

    /// Waits while the user holds or pauses Foxy (cancellable; checks every 10 ms). No time limit: the host ends a
    /// soft hold by itself, a pause only when the user says so. True when it waited and the window may have changed
    /// meanwhile (the caller reads it again).
    pub(super) fn wait_while_paused(&self) -> Result<bool> {
        let mut told: Option<UserWait> = None;
        // Where the change bus stood when the wait began: afterwards it says whether the window changed meanwhile.
        let since = foxy_eyes::bus::mark();
        while self.host.paused() {
            if self.cancelled() {
                return Err(Cancelled.into());
            }
            let why = self.host.pause_why();
            if told != Some(why) {
                self.host.pose(Pose::Shh);
                let status = TaskStatus::WaitingForYou { why };
                if told.is_none() || why != UserWait::Talking {
                    self.host.say(&status.line());
                }
                self.pulse.set(status);
                told = Some(why);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if told.is_none() {
            return Ok(false);
        }
        self.host.pose(Pose::Think);
        self.pulse.set(TaskStatus::Looking);
        // With the change bus running: nothing changed while waiting, nothing to read again; something did (the
        // user clicked, typed, switched windows), so let it settle first.
        if foxy_eyes::bus::running() {
            let now = Instant::now();
            if foxy_eyes::bus::wait_change(since, now, false).is_none() {
                return Ok(false);
            }
            foxy_eyes::bus::wait_quiet(Duration::from_millis(200), now + Duration::from_millis(800), false);
        }
        Ok(true)
    }

    /// Reads the window Foxy works in (with the shared cursor), else the window in front.
    fn look(&mut self) -> Result<()> {
        if let Some(r) = self.web_look() {
            return r;
        }
        self.pulse.set(TaskStatus::Looking);
        self.fresh = true;
        self.looked = true;
        let opts = SnapshotOptions { max_elements: SCENE_ELEMENTS };
        if let Some(w) = self.shared_window()
            && let Ok(scene) = self.eyes.snapshot_window(w, &opts)
        {
            self.scene = scene;
            self.scene.page_notes = foxy_web::user::page_notes(&self.scene);
            foxy_eyes::set_capture_window(w);
            aware::looked(w);
            return Ok(());
        }
        self.scene = self.eyes.snapshot(&opts)?;
        self.scene.page_notes = foxy_web::user::page_notes(&self.scene);
        foxy_eyes::set_capture_window(self.eyes.window());
        aware::looked(self.eyes.window());
        self.shared_looked();
        Ok(())
    }

    /// Wait until the screen stops changing: two equal reads 60 ms apart, at most 1.5 s. When `before` (the screen
    /// before acting) is given and the screen still looks the same, give the app up to 400 ms to react first.
    fn settle(&mut self, before: Option<u64>) -> Result<()> {
        // Foxy's browser: each action already waited for the page to settle (on its own events).
        if self.web.active {
            return self.look();
        }
        self.pulse.set(TaskStatus::Looking);
        // Event-driven when the change bus runs (see `aware`); the polling below is the fallback.
        let start = Instant::now();
        if let Some(reads) = self.settle_events(before)? {
            self.host.debug(&format!("settle: {} ms (events), changed {}, {reads} reads", start.elapsed().as_millis(), before != Some(self.scene.fingerprint())));
            return Ok(());
        }
        // The grace for a slow app runs from the last action, so time spent checking it already counts.
        let acted = self.acted_at.take().unwrap_or(start);
        if !std::mem::take(&mut self.fresh) {
            std::thread::sleep(Duration::from_millis(40));
            self.look()?;
        }
        let mut last = self.scene.fingerprint();
        while start.elapsed() < SETTLE_MAX {
            std::thread::sleep(Duration::from_millis(60));
            self.look()?;
            let now = self.scene.fingerprint();
            let unchanged_from_before = before == Some(now) && acted.elapsed() < REACT_GRACE;
            if now == last && !unchanged_from_before {
                break;
            }
            last = now;
        }
        self.host.debug(&format!("settle: {} ms (polling), changed {}", start.elapsed().as_millis(), before != Some(self.scene.fingerprint())));
        Ok(())
    }

    /// Make sure keys and clicks go to the app, never to Foxy's own windows (e.g. the chat popup).
    fn away_from_foxy(&self) {
        let fg = foxy_hands::foreground_window();
        if fg != 0
            && foxy_hands::window_process_id(fg) == std::process::id()
            && let Some(target) = foxy_eyes::target_window()
        {
            let _ = foxy_hands::focus_window(target.hwnd);
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Waits until no element, value or title shows `text` any more (a spinner, "Loading…", a dialog closing).
    fn wait_until_gone(&mut self, text: &str, secs: f64) -> Result<String> {
        self.host.say(t(Msg::Waiting));
        let until = Instant::now() + Duration::from_secs_f64(secs.max(8.0));
        let needle = text.to_lowercase();
        let started = Instant::now();
        while Instant::now() < until {
            if self.cancelled() {
                return Err(Cancelled.into());
            }
            self.look()?;
            let there = self.scene.elements.iter().any(|e| {
                e.name.to_lowercase().contains(&needle) || e.value.as_deref().is_some_and(|v| v.to_lowercase().contains(&needle))
            }) || self.scene.window_title.to_lowercase().contains(&needle);
            if !there {
                return Ok(format!("\"{text}\" is gone (after {:.1} s)", started.elapsed().as_secs_f64()));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(format!("\"{text}\" is still there"))
    }

    /// Waits until the pixels of an area (an element id or [x, y, w, h]) change: canvases, games, videos, a
    /// progress drawn without elements. Reads what is visible on screen there.
    fn wait_until_changed(&mut self, area: &Value, coords: &Value, secs: f64) -> Result<String> {
        let rect = match area.as_u64() {
            Some(id) => self.scene.element(id as u32).ok_or_else(|| anyhow!("there is no element #{id} on the current screen"))?.rect,
            None => {
                let n: Vec<f64> = area.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
                if n.len() != 4 {
                    bail!("until_changed is an element id or [x, y, w, h]");
                }
                let c = act::Coords::parse(coords)?;
                let (x0, y0) = self.convert(n[0], n[1], c)?;
                let (x1, y1) = self.convert(n[0] + n[2], n[1] + n[3], c)?;
                Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs().max(1), (y1 - y0).abs().max(1))
            }
        };
        self.host.say(t(Msg::Waiting));
        let (first, got) = foxy_eyes::capture_pixels(rect)?;
        let until = Instant::now() + Duration::from_secs_f64(secs.max(1.0));
        let started = Instant::now();
        while Instant::now() < until {
            if self.cancelled() {
                return Err(Cancelled.into());
            }
            std::thread::sleep(Duration::from_millis(120));
            let (now, _) = foxy_eyes::capture_pixels(got)?;
            let n = foxy_hands::ink::changed(&first, &now, got.w as usize, got.h as usize, 24).count();
            // A blinking caret or a hover glow is a few dozen pixels; a real change is more.
            if n > 64.max((got.w as usize * got.h as usize) / 500) {
                return Ok(format!("the area changed ({n} pixels) after {:.1} s", started.elapsed().as_secs_f64()));
            }
        }
        Ok(format!("the area did not change in {secs:.1} s"))
    }

    /// Read the field back after typing so a dropped or changed character is caught right away.
    fn verify_typed(&mut self, text: &str, target: Option<&Element>) -> String {
        // Multi-line text may submit or move focus; only single-line text is checked.
        if text.contains('\n') || self.look().is_err() {
            return format!("typed {} characters (unverified: text with Enter is not read back)", text.chars().count());
        }
        let field = target
            .and_then(|t| self.scene.elements.iter().find(|e| !t.runtime_id.is_empty() && e.runtime_id == t.runtime_id))
            .or_else(|| self.scene.elements.iter().find(|e| e.focused));
        let typed = format!("typed {} characters", text.chars().count());
        match field {
            Some(f) if f.password => format!("{typed} (unverified: a password field can't be read back)"),
            Some(f) => match f.value.as_deref() {
                Some(v) if v.contains(text) => format!("{typed}; verified: the field now shows it exactly"),
                Some(v) => format!(
                    "{typed}, but the field shows \"{}\": check it and fix it if it is wrong (unverified)",
                    clip(v, 160)
                ),
                None => format!("{typed} (unverified: the field shows no text)"),
            },
            None => format!("{typed} (unverified: no field to read back)"),
        }
    }

    /// Moves a slider to `value`: UI Automation first (native sliders take it at once), else focus it and press arrow
    /// keys, measuring how far one press moves it (web sliders such as YouTube's volume ignore UIA values).
    fn set_level(&mut self, el: &Element, level: Level, value: &str) -> Result<String> {
        let target = foxy_eyes::parse_number(value)
            .ok_or_else(|| anyhow!("\"{value}\" is not a number; {} goes from {} to {}", label(el), level.min, level.max))?
            .clamp(level.min, level.max);
        let tolerance = ((level.max - level.min) * 0.01).max(1e-9);
        let pause = || std::thread::sleep(Duration::from_millis(150));
        if self.eyes.set_value(el, &target.to_string()).is_ok() {
            pause();
            if let Ok(Some(now)) = self.eyes.level(el)
                && (now.value - target).abs() <= tolerance
            {
                return Ok(format!("{} is now {} (verified, through UI Automation)", label(el), show_level(now)));
            }
        }
        if !self.shared() {
            self.eyes.focus(el)?;
        }
        let mut now = self.eyes.level(el)?.unwrap_or(level);
        for (more, less) in [("up", "down"), ("right", "left")] {
            if (now.value - target).abs() <= tolerance {
                break;
            }
            let before = now.value;
            self.slider_keys(el, if target > before { more } else { less })?;
            pause();
            now = self.eyes.level(el)?.unwrap_or(now);
            let step = (now.value - before).abs();
            if step <= 0.0 {
                continue;
            }
            let presses = (((target - now.value).abs() / step).round() as usize).min(MAX_SLIDER_PRESSES);
            if presses > 0 {
                let key = if target > now.value { more } else { less };
                self.slider_keys(el, &vec![key; presses].join(" "))?;
                pause();
                now = self.eyes.level(el)?.unwrap_or(now);
            }
            return Ok(format!("{} is now {} (verified; arrow keys, {} per press)", label(el), show_level(now), num(step)));
        }
        if (now.value - target).abs() <= tolerance {
            return Ok(format!("{} is now {} (verified)", label(el), show_level(now)));
        }
        bail!("{} did not move (UI Automation and arrow keys both failed); click on its track instead", label(el))
    }

    /// Arrow keys for a slider: the real keyboard (borrowed for a moment with the shared cursor).
    fn slider_keys(&mut self, el: &Element, combo: &str) -> Result<()> {
        if self.shared() { self.shared_slider_keys(el, combo) } else { foxy_hands::press_keys(combo, &self.cancel) }
    }

    /// Sets a text field's whole value through UI Automation, then reads it back.
    fn set_text(&mut self, el: &Element, value: &str) -> Result<String> {
        let (how, check) = self.eyes.set_value_checked(el, value)?;
        if el.password {
            return Ok(format!("{how}; unverified (a password field can't be read back)"));
        }
        let fix = if check.is_verified() { "" } else { ": check it, or use type_text" };
        Ok(format!("{how}; {check}{fix}"))
    }

    fn element(&self, args: &Value) -> Result<Option<Element>> {
        match args["id"].as_u64() {
            None => Ok(None),
            Some(id) => self
                .scene
                .element(id as u32)
                .cloned()
                .map(Some)
                .ok_or_else(|| anyhow!("there is no element #{id} on the current screen")),
        }
    }

    /// The guard decides; Approve asks the user; Blocked refuses.
    fn check(&self, verdict: Verdict, action: &str) -> Result<()> {
        match verdict.risk {
            Risk::Safe | Risk::Notice => Ok(()),
            Risk::Blocked => bail!("blocked by Foxy's guard: {}", verdict.reason),
            Risk::Approve if foxy_guard::full_access() => {
                self.host.say(&tf(Msg::FullAccessStep, &[("action", &action), ("reason", &verdict.reason)]));
                Ok(())
            }
            Risk::Approve => {
                // The user may have just said something that changes this step: the model reads it first.
                if self.host.steer_pending() {
                    bail!("skipped: the user just said something (below); read it before asking for this step");
                }
                self.wait_while_paused()?;
                self.host.driving(false);
                self.host.pose(Pose::Ask);
                self.pulse.set(TaskStatus::WaitingForYou { why: UserWait::Approval });
                let ok = self.host.approve(action, &verdict.reason);
                self.pulse.set(TaskStatus::Acting { what: String::new() });
                if ok { Ok(()) } else { bail!("the user declined: {action}") }
            }
        }
    }

    fn start_driving(&self, pose: Pose, say: &str) {
        self.host.pose(pose);
        self.host.say(say);
        // With the shared cursor the window in front is the user's business: Foxy acts on his own window.
        if !self.shared() {
            self.away_from_foxy();
        }
        self.host.driving(true);
    }

    fn execute(&mut self, call: &ToolCall) -> Result<String> {
        let a = &call.arguments;
        let app_acts = foxy_apps::describe().iter().any(|t| t.name == call.name && t.risk > Risk::Safe);
        if self.read_only && (ACTING_TOOLS.contains(&call.name.as_str()) || app_acts) {
            bail!("Foxy is in read-only mode (FOXY_READ_ONLY=1): it can look but not act");
        }
        // Never repeat the exact same action on an unchanged screen three times in a row.
        let key = format!("{}{}{}", call.name, a, self.scene.fingerprint());
        if self.last_calls.iter().rev().take(2).filter(|k| **k == key).count() == 2 {
            bail!("this exact action already ran twice on this same screen without effect; try a different approach");
        }
        self.last_calls.push(key);
        let google = self.google_search(call);
        let call = google.as_ref().unwrap_or(call);
        let a = &call.arguments;
        if let Some(r) = self.web_execute(call) {
            return r;
        }

        match call.name.as_str() {
            "click" => {
                let el = self.element(a)?;
                if let Some(e) = el.as_ref().filter(|e| e.hidden) {
                    // No area to click: activate it through UI Automation instead.
                    self.check(foxy_guard::classify_click(Some(e), &self.scene), &format!("click {}", label(e)))?;
                    self.start_driving(Pose::Type, &format!("Clicking {}", label(e)));
                    let (how, check) = self.eyes.perform(e, foxy_eyes::Action::Invoke)?;
                    return Ok(format!("{how} {} through UI Automation (it has no area to click); {check}", label(e)));
                }
                let (x, y, label) = match &el {
                    Some(e) if !e.rect.is_empty() => {
                        let (x, y) = e.rect.center();
                        (x, y, format!("\"{}\"", if e.name.is_empty() { &e.role } else { &e.name }))
                    }
                    Some(e) => bail!("element #{} has no visible area", e.id),
                    None => match (a["x"].as_i64(), a["y"].as_i64(), a["image_x"].as_i64(), a["image_y"].as_i64()) {
                        _ if a["gx"].is_number() && a["gy"].is_number() => {
                            let r = if self.scene.window_rect.is_empty() { foxy_eyes::virtual_screen() } else { self.scene.window_rect };
                            let (x, y) = act::grid_point(r, a["gx"].as_f64().unwrap_or(0.0), a["gy"].as_f64().unwrap_or(0.0));
                            (x, y, format!("({x}, {y}) [grid {}, {}]", a["gx"], a["gy"]))
                        }
                        (_, _, Some(ix), Some(iy)) => {
                            let shot = self.shot.ok_or_else(|| anyhow!("there is no screenshot to click in; call see_screen first"))?;
                            let (x, y) = shot.to_screen(ix, iy);
                            (x, y, format!("({x}, {y}) [image {ix}, {iy}]"))
                        }
                        (Some(x), Some(y), _, _) => (x as i32, y as i32, format!("({x}, {y})")),
                        _ => bail!("click needs an id, x and y, or image_x and image_y"),
                    },
                };
                let button = act::button_arg(&a["button"]);
                let count = match (a["count"].as_u64(), a["double"].as_bool()) {
                    (Some(n), _) => n.clamp(1, 3) as u8,
                    (None, Some(true)) => 2,
                    _ => 1,
                };
                let hold_ms = a["hold_ms"].as_u64().unwrap_or(0).min(10_000);
                let mods = Modifier::parse(a["modifiers"].as_str().unwrap_or(""))?;
                let label = match a["modifiers"].as_str().filter(|_| !mods.is_empty()) {
                    Some(m) => format!("{label} holding {m}"),
                    None => label,
                };
                self.check(foxy_guard::classify_click(el.as_ref(), &self.scene), &format!("click {label}"))?;
                if let Some(e) = &el {
                    self.host.target(e.rect);
                }
                self.start_driving(Pose::Type, &format!("Clicking {label}"));
                if self.shared() {
                    return self.shared_click(el, (x, y), &label, shared::ClickHow { button, count, mods: &mods, hold_ms });
                }
                let before = self.marks();
                if hold_ms > 0 {
                    foxy_hands::move_to(x, y, &self.cancel)?;
                    foxy_hands::stroke::long_press(x, y, button, &mods, hold_ms, &self.cancel)?;
                } else {
                    foxy_hands::click_with(x, y, button, count, &mods, &self.cancel)?;
                }
                let seen = self.observe(&before, Path::Input);
                Ok(format!("clicked {label}; {seen}"))
            }
            "type_text" => {
                aware::sync_layout();
                let raw = a["text"].as_str().ok_or_else(|| anyhow!("type_text needs text"))?;
                let (body, submit, unescaped) = shared::split_submit(raw, a["submit"].as_bool() == Some(true));
                let text = body.as_str();
                let el = self.element(a)?;
                self.check(foxy_guard::classify_type(text, el.as_ref(), &self.scene), &format!("type \"{}\"", clip(text, 60)))?;
                if submit || text.contains('\n') {
                    // Enter inside typed text can commit things too.
                    self.check(foxy_guard::classify_keys("enter", &self.scene), "press Enter after typing")?;
                }
                if let Some(e) = el.as_ref().filter(|e| e.hidden) {
                    bail!("{} has no area to click into; use set_value for it", label(e));
                }
                let paste = a["paste"].as_bool() == Some(true);
                let method = match a["method"].as_str().map(str::trim) {
                    Some("keys" | "keyboard") => shared::Method::Keys,
                    Some("scancodes" | "scancode" | "game") => shared::Method::Scancodes,
                    _ => shared::Method::Auto,
                };
                if let Some(e) = &el {
                    self.host.target(e.rect);
                }
                self.start_driving(Pose::Type, if paste { "Pasting…" } else { "Typing…" });
                let note = if unescaped { " (the trailing \\n was taken as Enter)" } else { "" };
                if self.shared() {
                    return self.shared_type(text, el, shared::TypeHow { paste, submit, method }).map(|r| format!("{r}{note}"));
                }
                if let Some(e) = &el {
                    let (x, y) = e.rect.center();
                    foxy_hands::click(x, y, Button::Left, 1, &self.cancel)?;
                }
                let front = foxy_hands::foreground_top();
                let pasted = if method == shared::Method::Scancodes {
                    foxy_hands::type_scancodes(Some(front), text, &self.cancel)?;
                    false
                } else {
                    let lines = text.contains('\n');
                    let how = foxy_hands::Typing { paste: paste || lines, shift_enter: lines && shared::enter_sends(&self.scene.process), ..Default::default() };
                    foxy_hands::type_resumable(front, text, how, &self.cancel)?
                };
                let checked = self.verify_typed(text, el.as_ref());
                if submit {
                    foxy_hands::press_keys_into(front, "enter", &self.cancel)?;
                }
                let checked = if pasted { checked.replacen("typed", "pasted", 1) } else { checked };
                Ok(format!("{checked}{}{note}", if submit { ", then pressed Enter" } else { "" }))
            }
            "press_keys" => {
                let keys = a["keys"].as_str().ok_or_else(|| anyhow!("press_keys needs keys"))?;
                aware::sync_layout();
                for combo in keys.split_whitespace() {
                    self.check(foxy_guard::classify_keys(combo, &self.scene), &format!("press {combo}"))?;
                }
                self.start_driving(Pose::Type, &format!("Pressing {keys}"));
                if let Some(ms) = a["hold_ms"].as_u64().filter(|&ms| ms > 0) {
                    let ms = ms.min(30_000);
                    if self.shared() {
                        let ((), info) = self.borrowed(true, &format!("hold {keys}"), false, |run, flag| {
                            foxy_hands::hold_keys(Some(run.key_window()?), keys, ms, flag)
                        })?;
                        return Ok(format!("held {keys} for {ms} ms with the real keyboard ({} ms in all)", info.held.as_millis()));
                    }
                    foxy_hands::hold_keys(None, keys, ms, &self.cancel)?;
                    return Ok(format!("held {keys} for {ms} ms"));
                }
                if self.shared() {
                    return self.shared_keys(keys);
                }
                let before = self.marks();
                foxy_hands::press_keys(keys, &self.cancel)?;
                let seen = self.observe(&before, Path::Input);
                Ok(format!("pressed {keys}; {seen}"))
            }
            "scroll" => {
                let amount = a["amount"].as_i64().unwrap_or(3).clamp(-50, 50) as i32;
                let el = self.element(a)?.filter(|e| !e.hidden);
                let mut rect = el.as_ref().map(|e| e.rect).unwrap_or(self.scene.window_rect);
                // At a point (canvases, maps, games): the wheel goes where the pointer is.
                if !a["at"].is_null() {
                    let (p, _) = self.point_of(&a["at"], act::Coords::parse(&a["coords"])?)?;
                    rect = Rect::new(p.0, p.1, 1, 1);
                }
                let (x, y) = rect.center();
                let horizontal = a["horizontal"].as_bool() == Some(true);
                self.start_driving(Pose::Curious, "Scrolling");
                if horizontal {
                    if self.shared() {
                        self.glide(act::Gesture::Scroll, shared::Route::Borrow, (x, y))?;
                        let r = self.borrowed(true, "scroll sideways", true, |_, flag| foxy_hands::stroke::hscroll_now(x, y, amount, flag));
                        foxy_hands::ghost::release();
                        let ((), info) = r?;
                        return Ok(format!("scrolled {amount} sideways with the real wheel for {} ms (unverified)", info.held.as_millis()));
                    }
                    foxy_hands::stroke::hscroll_now(x, y, amount, &self.cancel)?;
                    return Ok(format!("scrolled {amount} sideways (unverified)"));
                }
                if self.shared() {
                    return self.shared_scroll(el.filter(|_| a["at"].is_null()), rect, amount);
                }
                foxy_hands::scroll(x, y, amount, &self.cancel)?;
                Ok(format!("scrolled {amount} (unverified)"))
            }
            "launch_app" => {
                let name = a["name"].as_str().ok_or_else(|| anyhow!("launch_app needs a name"))?;
                // "browser", "mail": the app the user really uses for it.
                let resolved = crate::environment::resolve_launch(name);
                let name = resolved.as_deref().unwrap_or(name);
                self.check(foxy_guard::classify_launch(name), &format!("open {name}"))?;
                self.start_driving(Pose::Type, &format!("Opening {name}"));
                let target = self.web.launch_target(name);
                let name = target.as_str();
                if self.shared() {
                    return self.shared_launch(name);
                }
                let before = window_key(&self.scene);
                let done = foxy_hands::launch(name)?;
                // Wait for the launched window (or the page in an already open one) to come to the front, so the
                // next screen shows it instead of whatever was there before. Slow apps get up to 3 s.
                let started = Instant::now();
                std::thread::sleep(Duration::from_millis(250));
                while started.elapsed() < LAUNCH_WAIT {
                    if self.cancelled() {
                        return Err(Cancelled.into());
                    }
                    if self.look().is_ok() && window_key(&self.scene) != before {
                        return Ok(format!("{done} (verified: \"{}\" is in front)", clip(&self.scene.window_title, 60)));
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                Ok(format!("{done}; no new window came to the front yet (it may still be starting: wait, or check the screen)"))
            }
            "focus_window" => {
                let title = a["title"].as_str().ok_or_else(|| anyhow!("focus_window needs a title"))?;
                self.host.say(&tf(Msg::SwitchingTo, &[("title", &title)]));
                if self.shared() {
                    return self.shared_focus(title);
                }
                foxy_hands::focus_by_title(title).map(|t| format!("{t} is in front (verified)"))
            }
            "set_value" => {
                let el = self.element(a)?.ok_or_else(|| anyhow!("set_value needs the id of the element to set"))?;
                let value = match &a["value"] {
                    Value::String(v) => v.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => bail!("set_value needs a value"),
                };
                let what = format!("set {} to \"{}\"", label(&el), clip(&value, 60));
                self.check(foxy_guard::classify_set_value(&value, &el, &self.scene), &what)?;
                if !el.hidden {
                    self.host.target(el.rect);
                }
                self.start_driving(Pose::Type, &format!("Setting {}", label(&el)));
                match el.level {
                    Some(level) => self.set_level(&el, level, &value),
                    None => self.set_text(&el, &value),
                }
            }
            "knowledge" => Ok(self.knowledge_tool(a)),
            "settings" => Ok(knowledge::settings_tool(a)),
            "run_workflow" => self.run_workflow(a),
            "read_text" => {
                self.host.pose(Pose::Curious);
                self.host.say(t(Msg::ReadingWindow));
                // A terminal gives its exact text (the console buffer), never OCR.
                if let Some(text) = self.terminal_read() {
                    return Ok(text);
                }
                // A web page or document gives its whole text at once (also what is scrolled away): far better
                // than OCR of the visible pixels.
                if let Some(doc) = page_document(&self.scene)
                    && let Ok(Some(text)) = self.eyes.text(doc, PAGE_TEXT_FETCH)
                {
                    let text = tidy_page_text(&text);
                    if text.chars().count() >= PAGE_TEXT_MIN {
                        return Ok(page_excerpt(&text, a["offset"].as_u64().unwrap_or(0) as usize));
                    }
                }
                // The window Foxy works in (it may be behind the user's window: OCR reads what is visible there).
                let lines = foxy_eyes::ocr((!self.scene.window_rect.is_empty()).then_some(self.scene.window_rect))?;
                if lines.is_empty() {
                    return Ok("no text found".into());
                }
                Ok(lines
                    .iter()
                    .take(120)
                    .map(|l| format!("\"{}\" [{},{} {}x{}]", l.text, l.rect.x, l.rect.y, l.rect.w, l.rect.h))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "wait" => {
                let secs = a["seconds"].as_f64().unwrap_or(2.0).clamp(0.1, 15.0);
                self.host.pose(Pose::Shh);
                if a["until_ready"].as_bool() == Some(true) {
                    return self.wait_ready_tool(secs);
                }
                if let Some(gone) = a["until_gone"].as_str() {
                    return self.wait_until_gone(gone, secs);
                }
                if !a["until_changed"].is_null() {
                    return self.wait_until_changed(&a["until_changed"], &a["coords"], secs);
                }
                if let Some(text) = a["until_text"].as_str() {
                    self.host.say(&tf(Msg::WaitingFor, &[("text", &clip(text, 40))]));
                    let until = Instant::now() + Duration::from_secs_f64(secs.max(8.0));
                    let needle = text.to_lowercase();
                    while Instant::now() < until {
                        if self.cancelled() {
                            return Err(Cancelled.into());
                        }
                        self.look()?;
                        let found = self.scene.elements.iter().any(|e| {
                            e.name.to_lowercase().contains(&needle)
                                || e.value.as_deref().is_some_and(|v| v.to_lowercase().contains(&needle))
                        }) || self.scene.window_title.to_lowercase().contains(&needle);
                        if found {
                            return Ok(format!("\"{text}\" appeared"));
                        }
                        std::thread::sleep(Duration::from_millis(150));
                    }
                    Ok(format!("\"{text}\" did not appear in time"))
                } else {
                    self.host.say(t(Msg::Waiting));
                    let until = Instant::now() + Duration::from_secs_f64(secs);
                    while Instant::now() < until {
                        if self.cancelled() {
                            return Err(Cancelled.into());
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Ok(format!("waited {secs:.1} s"))
                }
            }
            "look" => Ok("the screen table follows".into()),
            "find_item" => self.find_item_tool(a),
            "see_screen" => {
                if !self.vision {
                    return Ok("this model can't read images; use read_text to read the window instead".into());
                }
                self.want_shot = true;
                if let Some(e) = self.element(&json!({ "id": a["zoom"] }))?.filter(|e| !e.hidden && !e.rect.is_empty()) {
                    self.want_zoom = Some(e.rect.inflate(24));
                    return Ok(format!("a close-up of {} will be attached after the next screen", label(&e)));
                }
                Ok("a screenshot of the window will be attached after the next screen".into())
            }
            "ask_user" => {
                let q = a["question"].as_str().unwrap_or("Can you tell me more?");
                self.host.pose(Pose::Ask);
                match self.host.ask(q) {
                    Some(answer) => Ok(format!("the user answered: {answer}")),
                    None => Ok("the user did not answer".into()),
                }
            }
            // Typed app APIs (Office, files): no mouse or keyboard; the guard judges the real paths and content.
            name if foxy_apps::is_app_tool(name) => {
                let pre = foxy_apps::preflight(name, a)?;
                let verdict = foxy_guard::classify_app_action(&foxy_guard::AppAction {
                    tool: name,
                    hint: pre.hint,
                    paths: &pre.paths,
                    content: &pre.content,
                    overwrites: pre.overwrites,
                });
                // check() asks on Approve and fails on Blocked or a "no": reaching the call means it was allowed.
                self.check(verdict, &pre.action)?;
                self.host.pose(Pose::Type);
                self.host.say(&clip(&pre.action, 80));
                Ok(foxy_apps::call(name, a, foxy_apps::Permit { overwrite: pre.overwrites })?.to_text())
            }
            other => match self.act_tool(other, a) {
                Some(result) => result,
                None => bail!("unknown tool {other}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_says_exactly_what_is_happening() {
        let c = |name: &str, args: Value| crate::llm::ToolCall { id: String::new(), name: name.into(), arguments: args };
        let what = |s: TaskStatus| s.line();
        assert_eq!(what(phase_of(&c("click", json!({"id": 3})), "Save")), "Clicking “Save”");
        assert_eq!(what(phase_of(&c("click", json!({"x": 3, "y": 4})), "")), "Clicking");
        assert_eq!(what(phase_of(&c("type_text", json!({"id": 5})), "Search")), "Typing into “Search”");
        assert_eq!(what(phase_of(&c("press_keys", json!({"keys": "ctrl+s"})), "")), "Pressing ctrl+s");
        assert_eq!(what(phase_of(&c("wait", json!({"until_text": "Done"})), "")), "Waiting for “Done”");
        assert_eq!(what(phase_of(&c("launch_app", json!({"name": "Paint"})), "")), "Opening Paint");
        assert_eq!(phase_of(&c("see_screen", json!({})), ""), TaskStatus::Looking);
        let long = "x".repeat(80);
        assert!(what(phase_of(&c("click", json!({"id": 1})), &long)).chars().count() < 60, "long names are cut");
        assert_eq!(what(phase_of(&c("some_new_tool", json!({})), "")), "Working");
    }

    #[test]
    fn spots_announcements_that_are_not_answers() {
        for t in ["I'll open Notepad.", "Let me check the settings:", "Je vais ouvrir le Bloc-notes.", "Looking…", ""] {
            assert!(sounds_like_intent(t), "{t}");
        }
        for t in ["Windows 11 Pro, version 24H2.", "12 × 7 = 84.", "Hi Kira! What can I do for you?"] {
            assert!(!sounds_like_intent(t), "{t}");
        }
    }

    #[test]
    fn small_talk_skips_the_screen_but_requests_never_do() {
        for t in ["hi", "Hi!", "hello foxy", "thanks", "thank you so much", "Bonjour", "salut Foxy !", "merci beaucoup", "ça va ?", "how are you?", "good morning", "bye"] {
            assert!(is_small_talk(t), "{t}");
        }
        for t in ["hi open notepad", "bonjour, ouvre la calculatrice", "thanks, now close it", "what's on my screen?", "", "hi what time is it", "salut tu peux fermer chrome"] {
            assert!(!is_small_talk(t), "{t}");
        }
    }

    #[test]
    fn small_talk_answers_in_its_own_language_or_the_interface_one() {
        // "Hallo foxy." got "Hallo Kira! How can I help you today?": one language, always.
        let lang = |t: &str| router::decide(t, false).lang.map(router::language_name);
        assert_eq!(lang("salut"), Some("French"), "one word that only French has");
        assert_eq!(lang("ok"), None, "one ambiguous word: the interface language");
        assert_eq!(lang("merci beaucoup foxy"), Some("French"));
        assert_eq!(lang("thanks a lot foxy"), Some("English"));
        assert_eq!(lang("Hallo foxy, wie geht's?"), Some("German"));
        assert_eq!(lang("foxy"), None);
        let detected = language_line("German", true);
        assert!(detected.contains("every word") && detected.matches("German").count() == 2);
        let fallback = language_line("English", false);
        assert!(fallback.contains("too short") && fallback.contains("English"));
    }

    #[test]
    fn the_reply_language_falls_back_to_the_installers() {
        assert_eq!(fallback_language(Some("fr")), "French");
        assert_eq!(fallback_language(Some("pt-BR")), "Brazilian Portuguese");
        assert_eq!(fallback_language(Some("zh_TW")), "Traditional Chinese");
        assert_eq!(fallback_language(Some("zhcn")), "Simplified Chinese");
        assert_eq!(fallback_language(Some("ar")), "Arabic");
        assert_eq!(fallback_language(Some("en")), "English");
        // Missing, "auto" or unknown: the Windows display language (English when Foxy doesn't speak it).
        let windows = i18n::Lang::Auto.english_name();
        assert_eq!(fallback_language(None), windows);
        assert_eq!(fallback_language(Some("auto")), windows);
        assert_eq!(fallback_language(Some("xx")), windows);
    }

    #[test]
    fn only_acting_tools_bring_out_the_cursor() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Recorder(Mutex<Vec<bool>>);
        impl Host for Recorder {
            fn say(&self, _: &str) {}
            fn pose(&self, _: Pose) {}
            fn target(&self, _: Rect) {}
            fn approve(&self, _: &str, _: &str) -> bool {
                false
            }
            fn ask(&self, _: &str) -> Option<String> {
                None
            }
            fn driving(&self, on: bool) {
                self.0.lock().unwrap().push(on);
            }
        }
        let host = Recorder::default();
        for tool in ["look", "see_screen", "read_text", "wait", "ask_user", "done"] {
            assert!(!drive(&host, tool), "{tool}");
        }
        assert!(host.0.lock().unwrap().is_empty(), "chat and look-only turns never show the cursor");
        for tool in ["click", "type_text", "press_keys", "scroll", "set_value", "launch_app"] {
            assert!(drive(&host, tool), "{tool}");
        }
        assert_eq!(host.0.lock().unwrap().len(), 6);
    }

    #[test]
    fn batches_stop_when_a_target_changed() {
        let el = |id: u32, rect: Rect, enabled: bool| Element { id, role: "button".into(), name: "b".into(), runtime_id: format!("r{id}"), rect, enabled, ..Default::default() };
        let planned = Scene { elements: vec![el(1, Rect::new(0, 0, 100, 40), true), el(2, Rect::new(0, 50, 100, 40), true)], ..Default::default() };
        let same = planned.clone();
        assert_eq!(target_changed(&planned, &same, 1), None);
        let moved = Scene { elements: vec![el(1, Rect::new(0, 200, 100, 40), true), el(2, Rect::new(0, 50, 100, 40), false)], ..Default::default() };
        assert_eq!(target_changed(&planned, &moved, 1), Some("skipped: target changed; replan"));
        assert!(target_changed(&planned, &moved, 2).unwrap().contains("disabled"));
        assert_eq!(target_changed(&planned, &Scene::default(), 1), Some("skipped: target changed; replan"), "gone");
        assert!((iou(Rect::new(0, 0, 10, 10), Rect::new(5, 0, 10, 10)) - 1.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn marks_skip_big_panes_and_hidden_elements() {
        let region = Rect::new(0, 0, 1000, 1000);
        let el = |id: u32, rect: Rect, hidden: bool| Element { id, rect, hidden, ..Default::default() };
        let scene = Scene { elements: vec![el(1, Rect::new(0, 0, 40, 20), false), el(2, Rect::new(0, 0, 900, 900), false), el(3, Rect::new(0, 0, 40, 20), true)], ..Default::default() };
        assert_eq!(marks_for(&scene, region), vec![(1, Rect::new(0, 0, 40, 20))]);
    }

    #[test]
    fn only_verified_results_skip_the_final_check() {
        assert!(confirmed("typed 11 characters; verified: the field now shows it exactly"));
        assert!(confirmed("invoked \"Sept\" through UI Automation; verified: the screen changed"));
        assert!(!confirmed("pressed ctrl+a with the real keyboard for 66 ms; unverified: nothing visibly changed yet"));
        assert!(!confirmed("invoked X; unasserted: the call succeeded but nothing visibly changed yet"));
        assert!(!confirmed("clicked X"));
    }

    #[test]
    fn what_the_user_says_meanwhile_reaches_the_model() {
        let m = interjection_message("  no, the other file ");
        assert_eq!(m["role"], "user");
        assert_eq!(m["content"], "The user just said (while you were working): no, the other file");
    }

    #[test]
    fn a_request_naming_the_window_in_front_gets_its_screen_first() {
        let title = "Foxy eval form - Profil 1 – Microsoft Edge";
        assert!(names_window("The Edge window 'Foxy eval form' is open: fill it in", title));
        assert!(!names_window("open the Bluetooth settings", title));
        assert!(!names_window("open microsoft edge", title), "the app's own name is not a window title");
        assert!(!names_window("go to my profil", title), "single words are too loose");
    }

    #[test]
    fn notices_going_in_circles() {
        let r = |s: &str| s.to_string();
        assert!(!is_looping(&[], "click{\"id\":3}"));
        assert!(!is_looping(&[r("a"), r("b")], "a"));
        assert!(is_looping(&[r("a"), r("b"), r("a"), r("b")], "a"));
        assert!(!is_looping(&[r("a"), r("a"), r("x"), r("x"), r("x"), r("x"), r("x"), r("x")], "a"));
        assert!(!is_looping(&[r(""), r("")], ""));
    }

    #[test]
    fn shortening_drops_screens_shots_and_long_results_but_keeps_the_turns() {
        let screen = |n: u32| json!({ "role": "user", "content": format!("Screen now:\n{n}") });
        let shot = shot_message(b"png", Shot { rect: Rect::new(0, 0, 10, 10), w: 10, h: 10 });
        let turn = json!({ "role": "assistant", "content": "Opening Notepad.", "tool_calls": [] });
        let long = json!({ "role": "tool", "tool_call_id": "t1", "content": "x".repeat(2000) });
        let latest = json!({ "role": "assistant", "content": "", "tool_calls": [] });
        let mut m = vec![
            json!({ "role": "system", "content": "s" }),
            json!({ "role": "user", "content": "Task: x" }),
            screen(1),
            turn.clone(),
            long.clone(),
            screen(2),
            shot,
            latest,
            long.clone(),
        ];
        trim_history(&mut m);
        assert_eq!(m[8], long, "the results of the latest turn are not read yet: they stay whole");
        assert_eq!(m[2]["content"], OLD_SCREEN);
        assert_eq!(m[5]["content"], OLD_SCREEN, "the latest screen goes too: a full table follows");
        assert_eq!(m[6]["content"], OLD_SHOT);
        assert_eq!(m[3], turn, "the model's turns stay exactly (Claude's thinking is bound to them)");
        assert!(m[4]["content"].as_str().unwrap().chars().count() < 700);
        assert_eq!(m[1]["content"], "Task: x");
    }

    fn scene(process: &str) -> Scene {
        Scene { process: process.into(), window_class: "Chrome_WidgetWin_1".into(), ..Default::default() }
    }

    #[test]
    fn app_tips_are_sent_once_per_app_per_task() {
        let mut sent = HashSet::new();
        let first = app_tips(&scene("chrome.exe"), &mut sent).expect("tips for Chrome");
        let text = first["content"].as_str().unwrap();
        assert!(text.starts_with("App tips for Web browser (chrome.exe)"));
        assert!(text.contains("ctrl+l"));
        assert!(app_tips(&scene("CHROME.EXE"), &mut sent).is_none(), "same app again");
        assert!(app_tips(&scene("msedge.exe"), &mut sent).is_none(), "same family (browsers) again");
        assert!(app_tips(&scene("notepad.exe"), &mut sent).is_some(), "a new app gets its tips");
        assert!(app_tips(&scene("unknown.exe"), &mut sent).is_none());
        assert!(app_tips(&scene("chrome.exe"), &mut HashSet::new()).is_some(), "a new task starts over");
    }

    #[test]
    fn site_tips_come_once_when_the_site_shows_up() {
        let mut sent = HashSet::new();
        let mut yt = scene("chrome.exe");
        yt.window_title = "Lofi - YouTube - Google Chrome".into();
        let first = app_tips(&yt, &mut sent).unwrap();
        let text = first["content"].as_str().unwrap();
        assert!(text.contains("App tips for Web browser") && text.contains("Site tips for YouTube"));
        assert!(app_tips(&yt, &mut sent).is_none());
        let mut fresh = HashSet::new();
        app_tips(&scene("chrome.exe"), &mut fresh).unwrap();
        let later = app_tips(&yt, &mut fresh).unwrap();
        assert!(later["content"].as_str().unwrap().starts_with("Site tips for YouTube"), "browser tips not repeated");
    }

    #[test]
    fn app_tips_survive_screen_dropping() {
        let mut sent = HashSet::new();
        let tips = app_tips(&scene("notepad.exe"), &mut sent).unwrap();
        let screen = |n: u32| json!({ "role": "user", "content": format!("Screen now:\n{n}") });
        let mut m = vec![json!({ "role": "system", "content": "s" }), tips.clone(), screen(1), screen(2), screen(3)];
        trim_history(&mut m);
        assert_eq!(m[1], tips);
        assert_eq!(m[2]["content"], OLD_SCREEN);
    }

    #[test]
    fn task_message_names_the_user_when_known() {
        assert_eq!(task_message("open notepad", Some(" Kira "), &[]).get("content").unwrap(), "Task: open notepad\nThe user's name is Kira.");
        assert_eq!(task_message("open notepad", Some("  "), &[]).get("content").unwrap(), "Task: open notepad");
        assert_eq!(task_message("open notepad", None, &[]).get("content").unwrap(), "Task: open notepad");
    }

    #[test]
    fn task_message_carries_earlier_turns() {
        let earlier = vec![("open notepad".to_string(), "Notepad is open.".to_string())];
        let m = task_message("type hello in it", None, &earlier);
        let c = m["content"].as_str().unwrap();
        assert!(c.contains("- User: open notepad\n  Foxy: Notepad is open."));
        assert!(c.ends_with("Task: type hello in it"));
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        let cases = [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")];
        for (input, want) in cases {
            assert_eq!(base64(input.as_bytes()), want);
        }
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }

    #[test]
    fn reads_png_size_from_the_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(1280u32.to_be_bytes());
        png.extend(720u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1280, 720)));
        assert_eq!(png_size(b"not a png at all, sorry!"), None);
    }

    #[test]
    fn image_points_map_back_to_the_screen() {
        let shot = Shot { rect: Rect::new(100, 50, 1920, 1080), w: 1280, h: 720 };
        assert_eq!(shot.to_screen(0, 0), (100, 50));
        assert_eq!(shot.to_screen(640, 360), (1060, 590));
        assert_eq!(shot.to_screen(5000, -3), (100 + 1919, 50), "clamped to the image");
    }

    #[test]
    fn screenshots_can_be_replaced_by_a_placeholder() {
        let shot = shot_message(b"png", Shot { rect: Rect::new(0, 0, 10, 10), w: 10, h: 10 });
        assert!(is_shot(&shot));
        assert_eq!(shot["content"][1]["image_url"]["url"], "data:image/png;base64,cG5n");
        let screen = json!({ "role": "user", "content": "Screen now:\nx" });
        let mut m = vec![screen.clone(), shot];
        strip_shots(&mut m, OLD_SHOT);
        assert_eq!(m[0], screen);
        assert_eq!(m[1]["content"], OLD_SHOT);
        assert!(!m.iter().any(is_shot));
    }

    #[test]
    fn client_errors_may_mean_no_images() {
        assert!(may_refuse_images("model error 400: {\"error\":\"image_url is only supported by certain models\"}"));
        assert!(may_refuse_images("model error 400: 'messages.3.content' : value must be a string"));
        assert!(may_refuse_images("model error 404: No endpoints found that support image input"));
        assert!(!may_refuse_images("model error 401: invalid key"), "auth errors are not about images");
        let msg = friendly_model_error("model error 401: { \"message\": \"Incorrect API key provided: sk-ant-u***6AAA\" }");
        assert!(msg.contains("API key") && !msg.contains("sk-"), "{msg}");
        assert!(friendly_model_error("model error 503: overloaded").contains("trouble"));
        assert!(!may_refuse_images("model error 500: vision service down"), "server errors are retried by the client");
    }

    #[test]
    fn page_text_is_tidied_and_paged() {
        let raw = "\u{FFFC}\n\u{FFFC}\nTN\n  Search  \nSearch\n\u{A0}\u{A0}\n\u{EA9B}\nMe\u{A0}at the  zoo\n";
        assert_eq!(tidy_page_text(raw), "TN\nSearch\nMe at the zoo");
        let text = "é".repeat(PAGE_TEXT_MAX + 10);
        let first = page_excerpt(&text, 0);
        assert!(first.starts_with(&format!("Page text, characters 0-{PAGE_TEXT_MAX} of {}", PAGE_TEXT_MAX + 10)));
        assert!(first.ends_with(&format!("(more: read_text with offset {PAGE_TEXT_MAX})")));
        let rest = page_excerpt(&text, PAGE_TEXT_MAX);
        assert!(rest.contains(&format!("characters {PAGE_TEXT_MAX}-{}", PAGE_TEXT_MAX + 10)) && !rest.contains("(more"));
        assert!(page_excerpt("abc", 99).contains("characters 3-3 of 3"));
    }

    #[test]
    fn the_page_is_the_largest_visible_document() {
        let doc = |id: u32, w: i32, hidden: bool| Element {
            id,
            role: "document".into(),
            rect: Rect::new(0, 0, w, 100),
            hidden,
            ..Default::default()
        };
        let s = Scene { elements: vec![doc(1, 50, false), doc(2, 900, false), doc(3, 2000, true)], ..Default::default() };
        assert_eq!(page_document(&s).map(|e| e.id), Some(2));
        assert!(page_document(&Scene::default()).is_none());
        assert_eq!(show_level(Level { value: 40.0, min: 0.0, max: 100.0 }), "40 [0..100]");
        assert_eq!(show_level(Level { value: 0.5, min: 0.0, max: 1.0 }), "0.50 [0..1]");
    }

    #[test]
    fn poor_scenes_get_a_screenshot() {
        let named = |n: usize| {
            let elements = (0..n).map(|i| Element { id: i as u32, name: format!("b{i}"), ..Default::default() }).collect();
            Scene { process: "notepad.exe".into(), elements, ..Default::default() }
        };
        assert!(poor_scene(&named(3)));
        assert!(!poor_scene(&named(20)));
        assert!(poor_scene(&Scene { process: "MSTSC.EXE".into(), ..named(20) }), "remote desktops are always visual");
    }
}
