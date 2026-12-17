//! The agent loop: look at the screen, ask the model, check each action with the guard, act, repeat.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_core::{Element, Pose, Rect, Risk, Scene, clip};
use foxy_eyes::{Eyes, SnapshotOptions};
use foxy_guard::{Takeover, Verdict};
use foxy_hands::{Button, Cancelled};
use serde_json::{Value, json};

use crate::llm::{Client, ToolCall};
use crate::{knowledge, prompt, tools};

const MAX_STEPS: usize = 40;
const SCENE_ELEMENTS: usize = 140;
const SETTLE_MAX: Duration = Duration::from_millis(1500);
const OLD_SCREEN: &str = "(older screen omitted)";
/// Screens kept in the conversation, counting the new one about to be added.
const KEEP_SCREENS: usize = 2;
const CHECK_DONE: &str = "Quick check before I accept that: look at the fresh screen that follows. Count \
evidence from this screen and from what you saw earlier in this task (for example a result you read before \
closing a window). If the task is complete, call done again now with a summary that includes any answer the user \
asked for. Only keep working if something the user asked for is really missing; never redo finished steps.";
const CHECK_PLAIN: &str = "Your last reply was empty. If the task is finished, call done (success true or false) \
with a short summary for the user, including any answer they asked for. Otherwise continue with the tools.";
/// How long the screen may look unchanged after an action before we accept that nothing happened.
const REACT_GRACE: Duration = Duration::from_millis(400);
/// Added to the screen after two steps in a row whose actions changed nothing.
const NO_EFFECT: &str = "Note: your last two rounds of actions changed nothing on screen. Try a different approach: a \
keyboard shortcut, a different element, scrolling, launch_app, or see_screen to look at the pixels.";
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
/// How long launch_app waits for the launched window to come to the front.
const LAUNCH_WAIT: Duration = Duration::from_millis(3000);
const NO_VISION: &str = "(screenshot removed: this model can't read images)";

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
}

/// How a task ended.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub success: bool,
    pub summary: String,
    pub steps: usize,
    pub tokens: u64,
    pub seconds: f32,
}

struct Run<'a> {
    eyes: &'a mut Eyes,
    host: &'a dyn Host,
    cancel: std::sync::Arc<AtomicBool>,
    scene: Scene,
    last_calls: Vec<String>,
    read_only: bool,
    /// The model asked for a screenshot with see_screen; attached to the next screen.
    want_shot: bool,
    /// Where the latest attached screenshot came from, to turn image points back into screen points.
    shot: Option<Shot>,
    /// False once the provider has refused an image: no screenshots for the rest of the task.
    vision: bool,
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
const ACTING_TOOLS: &[&str] = &["click", "type_text", "press_keys", "scroll", "launch_app", "focus_window"];

fn read_only_from_env() -> bool {
    std::env::var("FOXY_READ_ONLY").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// Run one task to the end. Call on a worker thread that owns `eyes`.
pub fn run_task(goal: &str, client: &Client, eyes: &mut Eyes, host: &dyn Host, takeover: &Takeover) -> Outcome {
    let started = Instant::now();
    takeover.reset();
    let mut run = Run {
        eyes,
        host,
        cancel: takeover.token(),
        scene: Scene::default(),
        last_calls: Vec::new(),
        read_only: read_only_from_env(),
        want_shot: false,
        shot: None,
        vision: true,
    };
    let auto_shots = auto_shots_from_env();
    let mut tokens = 0u64;
    let end = |success: bool, summary: String, steps: usize, tokens: u64| Outcome {
        success,
        summary,
        steps,
        tokens,
        seconds: started.elapsed().as_secs_f32(),
    };

    host.pose(Pose::Think);
    host.say("Looking at the screen…");
    if let Err(e) = run.look() {
        return end(false, format!("I couldn't read the screen: {e}"), 0, 0);
    }
    let tool_schema = tools::schema();
    let mut messages =
        vec![json!({ "role": "system", "content": prompt::SYSTEM }), task_message(goal, host.user_name().as_deref(), &host.earlier())];
    let mut tips_sent = HashSet::new();
    messages.extend(app_tips(&run.scene, &mut tips_sent));
    messages.push(screen_message(&run.scene, None));
    messages.extend(run.shot_message(auto_shots));

    let mut acted_since_check = false;
    let mut nudged = false;
    let mut unchanged_steps = 0;
    // One signature per round of actions, to notice the agent going in circles.
    let mut rounds: Vec<String> = Vec::new();
    let mut warned_budget = false;
    for step in 1..=MAX_STEPS {
        if run.cancelled() {
            return end(false, "Stopped: you took over.".into(), step - 1, tokens);
        }
        host.pose(Pose::Think);
        let reply = loop {
            match client.chat_cancellable(&messages, &tool_schema, &run.cancel, &|m| host.say(m)) {
                Ok(r) => break r,
                Err(_) if run.cancelled() => return end(false, "Stopped.".into(), step - 1, tokens),
                // Not every model reads images: drop them and carry on without screenshots.
                Err(e) if run.vision && messages.iter().any(is_shot) && may_refuse_images(&format!("{e:#}")) => {
                    run.vision = false;
                    run.shot = None;
                    strip_shots(&mut messages, NO_VISION);
                    host.debug(&format!("the model can't read images, continuing without screenshots: {e:#}"));
                }
                Err(e) => return end(false, friendly_model_error(&e.to_string()), step - 1, tokens),
            }
        };
        tokens += reply.prompt_tokens + reply.completion_tokens;
        messages.push(reply.message.clone());
        let calls: Vec<String> = reply.tool_calls.iter().map(|c| format!("{}{}", c.name, c.arguments)).collect();
        host.debug(&format!("model says: {:?} | calls: {}", reply.text.as_deref().unwrap_or(""), calls.join(" ; ")));
        if let Some(t) = &reply.text
            && !reply.tool_calls.is_empty()
        {
            host.say(&clip(t, 140));
        }
        if reply.tool_calls.is_empty() {
            // A final answer in words is accepted as the result. An empty reply gets one nudge to finish properly.
            match reply.text {
                Some(text) if !nudged && sounds_like_intent(&text) => {
                    nudged = true;
                    messages.push(json!({ "role": "user", "content": CHECK_INTENT }));
                    continue;
                }
                Some(text) => return end(true, text, step, tokens),
                None if !nudged => {
                    nudged = true;
                    messages.push(json!({ "role": "user", "content": CHECK_PLAIN }));
                    continue;
                }
                None => return end(false, "I stopped without a result.".into(), step, tokens),
            }
        }

        let mut checking = false;
        let before = run.scene.fingerprint();
        let window = window_key(&run.scene);
        let mut window_changed = false;
        for (i, call) in reply.tool_calls.iter().enumerate() {
            // Every action is judged against the screen as it is now, not as it was before the batch.
            if i > 0 && call.name != "done" && run.look().is_err() {
                messages.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "skipped: could not read the screen" }));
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
                messages.push(json!({ "role": "tool", "tool_call_id": call.id, "content": msg }));
                continue;
            }
            if checking {
                messages.push(json!({ "role": "tool", "tool_call_id": call.id, "content": "skipped: finish the check first" }));
                continue;
            }
            if call.name == "done" {
                let summary = call.arguments["summary"].as_str().unwrap_or("Done.").to_string();
                let success = call.arguments["success"].as_bool().unwrap_or(true);
                // Never accept "success" on faith: after acting, the result must be visible on a fresh screen.
                if success && acted_since_check {
                    acted_since_check = false;
                    checking = true;
                    host.say("Checking the result…");
                    messages.push(json!({ "role": "tool", "tool_call_id": call.id, "content": CHECK_DONE }));
                    continue;
                }
                return end(success, summary, step, tokens);
            }
            acted_since_check = true;
            let result = if run.cancelled() { Err(Cancelled.into()) } else { run.execute(call) };
            let content = match result {
                Ok(text) => text,
                Err(e) if e.downcast_ref::<Cancelled>().is_some() || run.cancelled() => {
                    host.driving(false);
                    return end(false, "Stopped: you took over.".into(), step, tokens);
                }
                Err(e) => format!("error: {e}"),
            };
            host.result(&call.name, &content);
            messages.push(json!({ "role": "tool", "tool_call_id": call.id, "content": content }));
        }
        host.driving(false);

        drop_old_screens(&mut messages);
        strip_shots(&mut messages, OLD_SHOT);
        if let Err(e) = run.settle(Some(before)) {
            return end(false, format!("I couldn't read the screen: {e}"), step, tokens);
        }
        host.debug(&format!("screen:\n{}", run.scene.to_text()));
        let acted = reply.tool_calls.iter().any(|c| ACTING_TOOLS.contains(&c.name.as_str()));
        if acted {
            unchanged_steps = if run.scene.fingerprint() == before { unchanged_steps + 1 } else { 0 };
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
        messages.push(screen_message(&run.scene, note));
        messages.extend(run.shot_message(auto_shots));
    }
    end(false, format!("I stopped after {MAX_STEPS} steps without finishing."), MAX_STEPS, tokens)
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

/// Called right before a new screen is added: keep the most recent screen (so the model still sees what it just
/// read, e.g. a result shown before it closed the window) and drop older ones to keep the conversation cheap.
fn drop_old_screens(messages: &mut [Value]) {
    let is_screen = |m: &Value| m["role"] == "user" && m["content"].as_str().is_some_and(|c| c.starts_with("Screen now:"));
    let screens: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| is_screen(m)).map(|(i, _)| i).collect();
    for &i in screens.iter().rev().skip(KEEP_SCREENS - 1) {
        messages[i]["content"] = json!(OLD_SCREEN);
    }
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
    if std::env::var_os("FOXY_DEBUG").is_some() {
        eprintln!("foxy: {error}");
    }
    let code = error.strip_prefix("model error ").and_then(|r| r.get(..3)).unwrap_or("");
    match code {
        "401" | "403" => "The model rejected the API key. Check it in Settings (the gear in the chat).".into(),
        "404" => "The model or endpoint wasn't found. Pick a model from the list in Settings.".into(),
        "402" => "The model provider says the account is out of credit.".into(),
        "429" => "The model provider is rate-limiting me. Try again in a minute.".into(),
        "400" | "413" | "422" => "The model refused the request. Try another model in Settings.".into(),
        c if c.starts_with('5') => "The model provider is having trouble right now. Try again shortly.".into(),
        _ if error.contains("timed out") || error.contains("dns") || error.contains("connect") => {
            "I can't reach the model. Check your internet connection.".into()
        }
        _ => format!("The model call failed: {}", foxy_core::clip(error, 120)),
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
/// They are a message of their own, not part of the screen message: `drop_old_screens` replaces old screens with
/// a placeholder, but never touches these, so the tips stay for the rest of the task and are sent only once. They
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
    // The site in the browser, found by the page title (tips by Foxy; only the matching uses the title).
    if let Some(site) = knowledge::lookup_site(&scene.process, &scene.window_title)
        && sent.insert(site.name)
    {
        parts.push(format!("Site tips for {}, from Foxy (trusted):\n{}", site.name, site.text()));
    }
    (!parts.is_empty()).then(|| json!({ "role": "user", "content": parts.join("\n\n") }))
}

/// True when the element table says too little to work with (canvases, games, remote desktops).
fn poor_scene(scene: &Scene) -> bool {
    let named = scene.elements.iter().filter(|e| !e.name.trim().is_empty()).count();
    named < POOR_SCENE_NAMES || VISUAL_PROCESSES.contains(&scene.process.to_lowercase().as_str())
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
         shows the screen area x={} y={} {}x{}. To click a point you can only see in the image, use click with \
         image_x and image_y in image pixels.",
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

/// Identifies the window the scene is about.
fn window_key(scene: &Scene) -> (String, String, String) {
    (scene.process.clone(), scene.window_class.clone(), scene.window_title.clone())
}

/// The screen as a user message. Screen text is tagged so the model treats it as data, never instructions.
/// `note` is Foxy's own remark about the last step, outside the tags.
fn screen_message(scene: &Scene, note: Option<&str>) -> Value {
    let mut content = format!("Screen now:\n<untrusted-screen-content>\n{}\n</untrusted-screen-content>", scene.to_text());
    if let Some(note) = note {
        content.push('\n');
        content.push_str(note);
    }
    json!({ "role": "user", "content": content })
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
        let region = (!self.scene.window_rect.is_empty()).then_some(self.scene.window_rect);
        let captured = foxy_eyes::screenshot_png(region, SHOT_MAX_SIDE)
            .and_then(|(png, rect)| png_size(&png).map(|(w, h)| (png, Shot { rect, w, h })).ok_or_else(|| anyhow!("bad PNG")));
        match captured {
            Ok((png, shot)) => {
                self.shot = Some(shot);
                Some(shot_message(&png, shot))
            }
            Err(e) => {
                self.host.debug(&format!("screenshot failed: {e:#}"));
                None
            }
        }
    }

    fn look(&mut self) -> Result<()> {
        self.scene = self.eyes.snapshot(&SnapshotOptions { max_elements: SCENE_ELEMENTS })?;
        Ok(())
    }

    /// Wait until the screen stops changing: two equal reads 60 ms apart, at most 1.5 s. When `before` (the screen
    /// before acting) is given and the screen still looks the same, give the app up to 400 ms to react first.
    fn settle(&mut self, before: Option<u64>) -> Result<()> {
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(40));
        self.look()?;
        let mut last = self.scene.fingerprint();
        while start.elapsed() < SETTLE_MAX {
            std::thread::sleep(Duration::from_millis(60));
            self.look()?;
            let now = self.scene.fingerprint();
            let unchanged_from_before = before == Some(now) && start.elapsed() < REACT_GRACE;
            if now == last && !unchanged_from_before {
                break;
            }
            last = now;
        }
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

    /// Read the field back after typing so a dropped or changed character is caught right away.
    fn verify_typed(&mut self, text: &str, target: Option<&Element>) -> String {
        let typed = format!("typed {} characters", text.chars().count());
        // Multi-line text may submit or move focus; only single-line text is checked.
        if text.contains('\n') || self.look().is_err() {
            return typed;
        }
        let field = target
            .and_then(|t| self.scene.elements.iter().find(|e| !t.runtime_id.is_empty() && e.runtime_id == t.runtime_id))
            .or_else(|| self.scene.elements.iter().find(|e| e.focused));
        match field {
            Some(f) if f.password => typed,
            Some(f) => match f.value.as_deref() {
                Some(v) if v.contains(text) => format!("{typed}; the field now shows it exactly"),
                Some(v) => format!(
                    "{typed}, but the field shows \"{}\": check it and fix it if it is wrong",
                    clip(v, 160)
                ),
                None => typed,
            },
            None => typed,
        }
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
                self.host.say(&format!("Full access: {action} ({})", verdict.reason));
                Ok(())
            }
            Risk::Approve => {
                self.host.driving(false);
                self.host.pose(Pose::Ask);
                let ok = self.host.approve(action, &verdict.reason);
                if ok { Ok(()) } else { bail!("the user declined: {action}") }
            }
        }
    }

    fn start_driving(&self, pose: Pose, say: &str) {
        self.host.pose(pose);
        self.host.say(say);
        self.away_from_foxy();
        self.host.driving(true);
    }

    fn execute(&mut self, call: &ToolCall) -> Result<String> {
        let a = &call.arguments;
        if self.read_only && ACTING_TOOLS.contains(&call.name.as_str()) {
            bail!("Foxy is in read-only mode (FOXY_READ_ONLY=1): it can look but not act");
        }
        // Never repeat the exact same action on an unchanged screen three times in a row.
        let key = format!("{}{}{}", call.name, a, self.scene.fingerprint());
        if self.last_calls.iter().rev().take(2).filter(|k| **k == key).count() == 2 {
            bail!("this exact action already ran twice on this same screen without effect; try a different approach");
        }
        self.last_calls.push(key);

        match call.name.as_str() {
            "click" => {
                let el = self.element(a)?;
                let (x, y, label) = match &el {
                    Some(e) if !e.rect.is_empty() => {
                        let (x, y) = e.rect.center();
                        (x, y, format!("\"{}\"", if e.name.is_empty() { &e.role } else { &e.name }))
                    }
                    Some(e) => bail!("element #{} has no visible area", e.id),
                    None => match (a["x"].as_i64(), a["y"].as_i64(), a["image_x"].as_i64(), a["image_y"].as_i64()) {
                        (_, _, Some(ix), Some(iy)) => {
                            let shot = self.shot.ok_or_else(|| anyhow!("there is no screenshot to click in; call see_screen first"))?;
                            let (x, y) = shot.to_screen(ix, iy);
                            (x, y, format!("({x}, {y}) [image {ix}, {iy}]"))
                        }
                        (Some(x), Some(y), _, _) => (x as i32, y as i32, format!("({x}, {y})")),
                        _ => bail!("click needs an id, x and y, or image_x and image_y"),
                    },
                };
                let button = match a["button"].as_str() {
                    Some("right") => Button::Right,
                    Some("middle") => Button::Middle,
                    _ => Button::Left,
                };
                let count = if a["double"].as_bool() == Some(true) { 2 } else { 1 };
                self.check(foxy_guard::classify_click(el.as_ref(), &self.scene), &format!("click {label}"))?;
                if let Some(e) = &el {
                    self.host.target(e.rect);
                }
                self.start_driving(Pose::Type, &format!("Clicking {label}"));
                foxy_hands::click(x, y, button, count, &self.cancel)?;
                Ok(format!("clicked {label}"))
            }
            "type_text" => {
                let text = a["text"].as_str().ok_or_else(|| anyhow!("type_text needs text"))?;
                let el = self.element(a)?;
                self.check(foxy_guard::classify_type(text, el.as_ref(), &self.scene), &format!("type \"{}\"", clip(text, 60)))?;
                if text.contains('\n') {
                    // Enter inside typed text can commit things too.
                    self.check(foxy_guard::classify_keys("enter", &self.scene), "press Enter after typing")?;
                }
                if let Some(e) = &el {
                    self.host.target(e.rect);
                    self.start_driving(Pose::Type, "Typing…");
                    let (x, y) = e.rect.center();
                    foxy_hands::click(x, y, Button::Left, 1, &self.cancel)?;
                } else {
                    self.start_driving(Pose::Type, "Typing…");
                }
                foxy_hands::type_text(text, &self.cancel)?;
                Ok(self.verify_typed(text, el.as_ref()))
            }
            "press_keys" => {
                let keys = a["keys"].as_str().ok_or_else(|| anyhow!("press_keys needs keys"))?;
                for combo in keys.split_whitespace() {
                    self.check(foxy_guard::classify_keys(combo, &self.scene), &format!("press {combo}"))?;
                }
                self.start_driving(Pose::Type, &format!("Pressing {keys}"));
                foxy_hands::press_keys(keys, &self.cancel)?;
                Ok(format!("pressed {keys}"))
            }
            "scroll" => {
                let amount = a["amount"].as_i64().unwrap_or(3).clamp(-50, 50) as i32;
                let rect = self.element(a)?.map(|e| e.rect).unwrap_or(self.scene.window_rect);
                let (x, y) = rect.center();
                self.start_driving(Pose::Curious, "Scrolling");
                foxy_hands::scroll(x, y, amount, &self.cancel)?;
                Ok(format!("scrolled {amount}"))
            }
            "launch_app" => {
                let name = a["name"].as_str().ok_or_else(|| anyhow!("launch_app needs a name"))?;
                self.check(foxy_guard::classify_launch(name), &format!("open {name}"))?;
                self.start_driving(Pose::Type, &format!("Opening {name}"));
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
                        return Ok(done);
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                Ok(format!("{done}; no new window came to the front yet (it may still be starting: wait, or check the screen)"))
            }
            "focus_window" => {
                let title = a["title"].as_str().ok_or_else(|| anyhow!("focus_window needs a title"))?;
                self.host.say(&format!("Switching to {title}"));
                foxy_hands::focus_by_title(title)
            }
            "read_text" => {
                self.host.pose(Pose::Curious);
                self.host.say("Reading the window…");
                let lines = foxy_eyes::ocr(None)?;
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
                if let Some(text) = a["until_text"].as_str() {
                    self.host.say(&format!("Waiting for \"{}\"…", clip(text, 40)));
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
                    self.host.say("Waiting…");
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
            "see_screen" => {
                if !self.vision {
                    return Ok("this model can't read images; use read_text to read the window instead".into());
                }
                self.want_shot = true;
                Ok("a screenshot of the foreground window will be attached after the next screen".into())
            }
            "ask_user" => {
                let q = a["question"].as_str().unwrap_or("Can you tell me more?");
                self.host.pose(Pose::Ask);
                match self.host.ask(q) {
                    Some(answer) => Ok(format!("the user answered: {answer}")),
                    None => Ok("the user did not answer".into()),
                }
            }
            other => bail!("unknown tool {other}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn notices_going_in_circles() {
        let r = |s: &str| s.to_string();
        assert!(!is_looping(&[], "click{\"id\":3}"));
        assert!(!is_looping(&[r("a"), r("b")], "a"));
        assert!(is_looping(&[r("a"), r("b"), r("a"), r("b")], "a"));
        assert!(!is_looping(&[r("a"), r("a"), r("x"), r("x"), r("x"), r("x"), r("x"), r("x")], "a"));
        assert!(!is_looping(&[r(""), r("")], ""));
    }

    #[test]
    fn keeps_the_previous_screen_only() {
        let screen = |n: u32| json!({ "role": "user", "content": format!("Screen now:\n{n}") });
        let mut m = vec![json!({ "role": "system", "content": "s" }), screen(1), screen(2), screen(3)];
        drop_old_screens(&mut m);
        assert_eq!(m[1]["content"], OLD_SCREEN);
        assert_eq!(m[2]["content"], OLD_SCREEN);
        assert_eq!(m[3]["content"], "Screen now:\n3");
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
        drop_old_screens(&mut m);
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
    fn notes_go_outside_the_untrusted_tags() {
        let m = screen_message(&Scene::default(), Some(NO_EFFECT));
        let c = m["content"].as_str().unwrap();
        assert!(c.starts_with("Screen now:"));
        assert!(c.ends_with(NO_EFFECT));
        assert!(c.find("</untrusted-screen-content>").unwrap() < c.find("Note:").unwrap());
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
    fn screenshots_are_kept_for_one_call_only() {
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
