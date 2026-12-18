//! The shared-cursor engine (`FOXY_SHARED_CURSOR`, on by default): Foxy works next to the user instead of taking
//! over their mouse and keyboard.
//!
//! Foxy keeps his own window to work in ([`Desk`]): the window in front when the task started, then the windows
//! his actions open (a launched app, a dialog, a new window of the same app). The user may keep working in any
//! other window meanwhile. Foxy's orange pointer glides to each target on its own (`foxy_core::ghost`) and every
//! action is routed, cheapest first, and checked by its effect:
//!
//! | action | without the user's input (no-steal) | borrowed real input (last resort) |
//! |---|---|---|
//! | click by id | UIA invoke / toggle / select / expand / default action | fields (caret), right/double/modifier clicks, x,y points, elements UIA can't activate or that ignored it |
//! | type_text | `EM_REPLACESEL` into classic edit boxes; UIA value inserted at the caret | rich web editors, password fields, apps without either |
//! | press_keys | plain keys (enter, esc, tab, arrows, F-keys) posted to a classic control | shortcuts with modifiers; system keys (win+…) without bringing a window forward |
//! | scroll | UIA ScrollPattern; WM_MOUSEWHEEL posted to the control | apps that ignore both |
//! | set_value | UIA (as always) | arrow keys for web sliders |
//!
//! Keyboard focus is shared on Windows: keys go to the window in front. So every borrowed key press brings Foxy's
//! window forward for its few milliseconds (system-wide keys excepted) and the user's window comes back right
//! after; borrowed clicks need the point visible, so they bring the window forward too. The borrow waits until the
//! user's hands are still and stops at once if they move (see `foxy_hands::borrow`); it is retried, not fatal.
//!
//! Within a task Foxy remembers what failed per app (a route that errored, an element that ignored UI Automation)
//! and goes straight to what works next time.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use foxy_core::{Element, Rect, clip, presence};
use foxy_eyes::Inserted;
use foxy_hands::{Borrowed, Button, Interrupted, KeyKind, Modifier, post};

use super::act::{Gesture, shows_pointer};
use super::{LAUNCH_WAIT, Run, label, window_key};

/// Tries of a borrow the user keeps interrupting.
const BORROW_TRIES: usize = 3;
/// How long Foxy waits for the user to let go of a held modifier or button before giving up.
const HELD_WAIT: Duration = Duration::from_secs(60);
/// How long Foxy watches the screen after a click or key press to say what changed.
const EFFECT_WAIT: Duration = Duration::from_millis(300);
/// Roles a click places the caret in: that needs a real click.
const FIELD_ROLES: &[&str] = &["edit", "document"];

/// How an action reaches the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Route {
    /// UI Automation patterns: no input, no focus.
    Uia,
    /// Messages sent or posted to a classic control: no input, no focus.
    Message,
    /// The real mouse and keyboard, with Foxy's window in front for a moment.
    Borrow,
    /// The real keyboard for a system-wide key; no window needs to come forward.
    BorrowGlobal,
}

/// The kinds of action the memory tracks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Act {
    Click,
    Keys,
}

/// What Foxy learned during this task: routes that failed per app, and elements that ignored UI Automation.
#[derive(Default)]
pub(super) struct Memory {
    failed: HashSet<(String, Act, Route)>,
    /// Runtime ids of elements whose UI Automation click changed nothing: the next click uses the real mouse.
    stubborn: HashSet<String>,
}

impl Memory {
    pub(super) fn fail(&mut self, app: &str, act: Act, route: Route) {
        self.failed.insert((app.to_string(), act, route));
    }

    fn failed(&self, app: &str, act: Act, route: Route) -> bool {
        self.failed.contains(&(app.to_string(), act, route))
    }
}

/// The route for a click. Only a plain left click on an element that UI Automation can activate avoids the mouse.
pub(super) fn click_route(el: Option<&Element>, button: Button, count: u8, mods: bool, memory: &Memory, app: &str) -> Route {
    let Some(el) = el else { return Route::Borrow };
    if el.hidden {
        return Route::Uia;
    }
    let plain = button == Button::Left && count == 1 && !mods;
    let field = FIELD_ROLES.contains(&el.role.as_str());
    // Controls that ignored UI Automation in an earlier task too (learned across tasks, see `learn`).
    let refused = memory.stubborn.contains(&el.runtime_id) || memory.failed(app, Act::Click, Route::Uia) || crate::learn::needs_mouse(app, el);
    if plain && !field && !refused && !el.runtime_id.is_empty() { Route::Uia } else { Route::Borrow }
}

/// The route for keys: plain keys go straight to a classic control, system keys need no window in front.
pub(super) fn keys_route(kind: &KeyKind, control_class: Option<&str>, memory: &Memory, app: &str) -> Route {
    match kind {
        KeyKind::Global => Route::BorrowGlobal,
        KeyKind::Shortcut => Route::Borrow,
        KeyKind::Plain(_) => match control_class {
            Some(c) if post::takes_posted_keys(c) && !memory.failed(app, Act::Keys, Route::Message) => Route::Message,
            _ => Route::Borrow,
        },
    }
}

/// How a click clicks.
#[derive(Clone, Copy, Debug)]
pub(super) struct ClickHow<'a> {
    pub(super) button: Button,
    /// 1, 2 (double) or 3 (triple).
    pub(super) count: u8,
    pub(super) mods: &'a [Modifier],
    /// A long press: the button is held this long (0: a click).
    pub(super) hold_ms: u64,
}

/// How type_text types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TypeHow {
    /// Paste through the clipboard (restored after).
    pub(super) paste: bool,
    /// Press Enter once the text has landed (and was not typed twice).
    pub(super) submit: bool,
    pub(super) method: Method,
}

/// Which way the text goes in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Method {
    /// The cheapest that works: EM_REPLACESEL, UI Automation, then the real keyboard.
    #[default]
    Auto,
    /// The real keyboard only (web editors that ignore values, autocomplete that needs key events).
    Keys,
    /// Hardware scan codes (games, canvases reading the raw keyboard).
    Scancodes,
}

/// Characters typed per borrow of the real keyboard: a moment the user's hand on the mouse can't spoil.
const TYPE_PIECE: usize = 40;

/// The text and whether Enter follows: a final line break means "press Enter after typing" (also written as a
/// literal backslash-n by models that escape twice, when the text has no real line break), and `submit` says so
/// explicitly. Line breaks inside the text stay: they are new lines.
pub(super) fn split_submit(text: &str, submit: bool) -> (String, bool, bool) {
    if let Some(body) = text.strip_suffix('\n') {
        return (body.strip_suffix('\r').unwrap_or(body).to_string(), true, false);
    }
    if !text.contains('\n') && text.ends_with("\\n") && !text.ends_with("\\\\n") {
        return (text[..text.len() - 2].to_string(), true, true);
    }
    (text.to_string(), submit, false)
}

/// How many characters of `text` reached a field that held `before` and now holds `now`, when it holds exactly
/// `before` plus the start of `text` (line endings aside); None when it holds anything else.
pub(super) fn landed(before: &str, now: &str, text: &[char]) -> Option<usize> {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    let (before, now) = (norm(before), norm(now));
    let added: Vec<char> = now.strip_prefix(&before)?.chars().collect();
    let text: Vec<char> = norm(&text.iter().collect::<String>()).chars().collect();
    (added.len() <= text.len() && text[..added.len()] == added[..]).then_some(added.len())
}

/// Apps where Enter sends the message (chat apps, web pages): a new line inside the text is Shift+Enter there.
pub(super) fn enter_sends(process: &str) -> bool {
    const APPS: &[&str] = &[
        "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc", "zen", "discord", "slack", "teams", "whatsapp",
        "telegram", "signal", "messenger", "element", "skype", "ms-teams",
    ];
    let p = process.trim().to_lowercase();
    let stem = p.strip_suffix(".exe").unwrap_or(&p);
    APPS.iter().any(|a| stem == *a || stem.starts_with(&format!("{a}.")))
}

/// What a field shows after typing, compared with before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Typed {
    /// The text is there once more than before.
    Exact,
    /// The app reformatted it (input masks, phone numbers): the same letters and digits are there.
    Reformatted,
    /// The text is there twice more than before.
    Doubled,
    /// Nothing changed.
    Unchanged,
    /// The field holds something else.
    Different(String),
    /// The field can't be read.
    Unknown,
}

/// Compares a field before and after typing `text` (line endings normalised).
pub(super) fn judge_typed(before: Option<&str>, after: Option<&str>, text: &str) -> Typed {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    let Some(after) = after.map(norm) else { return Typed::Unknown };
    let text = norm(text);
    let before = before.map(norm).unwrap_or_default();
    if text.is_empty() {
        return if after == before { Typed::Exact } else { Typed::Different(after) };
    }
    let (was, now) = (before.matches(&text).count(), after.matches(&text).count());
    if now >= was + 2 && text.chars().count() >= 2 {
        return Typed::Doubled;
    }
    if now == was + 1 {
        return Typed::Exact;
    }
    // Rich editors read back their paragraphs with their own breaks ("a\n\nb" for "a\nb"): the same words with the
    // same spacing is the same text.
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let (t, b, a) = (squash(&text), squash(&before), squash(&after));
    if !t.is_empty() && text.contains(char::is_whitespace) && a.matches(&t).count() == b.matches(&t).count() + 1 {
        return Typed::Exact;
    }
    if after == before {
        return Typed::Unchanged;
    }
    let core = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let (t, b, a) = (core(&text), core(&before), core(&after));
    if !t.is_empty() && a.matches(&t).count() > b.matches(&t).count() {
        return Typed::Reformatted;
    }
    Typed::Different(after)
}

/// The window Foxy works in, and what he remembers about the task's routes.
pub(super) struct Desk {
    work: Option<isize>,
    /// The window to come back to when the dialog Foxy works in closes.
    owner: Option<isize>,
    pub(super) memory: Memory,
    /// Runtime id of the field Foxy last clicked or typed into: type_text without an id goes there.
    last_field: Option<String>,
    /// The classic edit control Foxy last typed into: plain keys go there.
    last_control: Option<isize>,
    /// Elements clicked through UI Automation this round, to learn which ones ignored it.
    round_uia: Vec<String>,
    /// Windows that existed and the window in front when the round started, to follow what Foxy's actions open.
    known: Vec<isize>,
    front: isize,
    round_start: Instant,
}

impl Desk {
    pub(super) fn new() -> Desk {
        Desk {
            work: None,
            owner: None,
            memory: Memory::default(),
            last_field: None,
            last_control: None,
            round_uia: Vec::new(),
            known: Vec::new(),
            front: 0,
            round_start: Instant::now(),
        }
    }

    /// The window to look at and act on now: Foxy's window, the modal dialog blocking it, or (when the dialog
    /// Foxy worked in has closed) the window it belonged to. None when there is none: look at the foreground.
    pub(super) fn current(&mut self) -> Option<isize> {
        let mut w = self.work.filter(|&w| foxy_hands::is_window(w));
        if w.is_none() {
            w = self.owner.take().filter(|&o| foxy_hands::is_window(o));
        }
        let mut w = w?;
        if let Some(dialog) = foxy_hands::modal_dialog(w) {
            self.owner = Some(w);
            w = dialog;
        }
        self.work = Some(w);
        Some(w)
    }

    /// Work in `to` from now on (a window Foxy's actions brought up, or the one the model switched to).
    pub(super) fn switch(&mut self, to: isize) {
        if self.work == Some(to) || to == 0 {
            return;
        }
        let owner = foxy_hands::owner_window(to);
        self.owner = (owner != 0).then_some(owner).or(self.work);
        self.work = Some(to);
        self.last_control = None;
        self.last_field = None;
    }

    pub(super) fn set(&mut self, w: isize) {
        if w != 0 {
            self.work = Some(w);
        }
    }

    pub(super) fn work(&self) -> Option<isize> {
        self.work
    }

    /// Before a round of actions.
    pub(super) fn start_round(&mut self) {
        self.round_uia.clear();
        self.known = foxy_hands::top_windows();
        self.front = foxy_hands::foreground_top();
        self.round_start = Instant::now();
    }

    /// After a round: learn which UI Automation clicks did nothing (`unchanged`), and follow a window Foxy's actions
    /// opened: one that came to the front while the user's hands were still, or a new window of the same app.
    /// True when Foxy now works in another window.
    pub(super) fn end_round(&mut self, unchanged: bool) -> bool {
        if unchanged {
            self.memory.stubborn.extend(self.round_uia.drain(..));
        }
        let me = std::process::id();
        let front = foxy_hands::foreground_top();
        let user_still = presence::idle() >= self.round_start.elapsed();
        if user_still && front != 0 && front != self.front && Some(front) != self.work && foxy_hands::window_process_id(front) != me {
            self.switch(front);
            return true;
        }
        if let Some(w) = self.work {
            let pid = foxy_hands::window_process_id(w);
            if let Some(&new) = foxy_hands::top_windows()
                .iter()
                .find(|&&h| !self.known.contains(&h) && pid != 0 && foxy_hands::window_process_id(h) == pid)
            {
                self.switch(new);
                return true;
            }
        }
        false
    }
}

/// What the screen looked like before an action, to say what it changed.
pub(super) struct Marks {
    print: u64,
    /// Where the change bus was (None when it isn't running).
    bus: Option<foxy_eyes::bus::Mark>,
    window: (String, String, String),
    focus: Option<String>,
}

/// How an action reached the app, for the certainty a result reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Path {
    /// UI Automation or a message: the call succeeded.
    Direct,
    /// Synthetic input.
    Input,
}

/// The certainty and the visible change of an action, e.g. "verified: now in window \"Save as\"". Synthetic input
/// is never more than unverified: the screen changing doesn't prove it did the right thing.
pub(super) fn describe_effect(changed: bool, window: Option<&str>, focus: Option<&str>, path: Path) -> String {
    let what = match (window, focus) {
        (Some(t), _) => format!("now in window \"{}\"", clip(t, 60)),
        (None, Some(f)) => format!("focus now on {f}"),
        (None, None) => "the screen changed".into(),
    };
    match (changed, path) {
        (true, Path::Direct) => format!("verified: {what}"),
        (true, Path::Input) => format!("unverified (synthetic input; screen changed: {what})"),
        (false, Path::Direct) => "unasserted: the call succeeded but nothing visibly changed yet".into(),
        (false, Path::Input) => "unverified (synthetic input; nothing changed yet)".into(),
    }
}

impl Run<'_> {
    pub(super) fn shared(&self) -> bool {
        self.desk.is_some()
    }

    fn app(&self) -> String {
        self.scene.process.trim().to_lowercase()
    }

    fn work(&self) -> Option<isize> {
        self.desk.as_ref().and_then(Desk::work)
    }

    /// Where the keys of a borrow may go, checked right before they are sent: Foxy's working window (or a window
    /// of the same app, such as the dialog his action opened), and only while it is in front at that moment.
    /// Anything else in front (the user's window, a notification that took the focus) fails the borrow, which then
    /// brings Foxy's window back and tries again: keys never follow the focus into a window Foxy isn't working in.
    pub(super) fn key_window(&self) -> Result<isize> {
        let front = foxy_hands::foreground_top();
        match self.work() {
            None => Ok(front),
            Some(w) if keys_may_go(w, front, foxy_hands::window_process_id) => Ok(front),
            Some(_) => Err(foxy_hands::FocusLost { now: String::new() }.into()),
        }
    }

    fn desk(&mut self) -> &mut Desk {
        self.desk.get_or_insert_with(Desk::new)
    }

    /// Foxy's own pointer glides to `p` (150-350 ms) when `g` through `route` really uses the mouse (see
    /// [`shows_pointer`]); the user's pointer stays where it is. Every pointer appearance goes through here.
    pub(super) fn glide(&self, g: Gesture, route: Route, p: (i32, i32)) -> Result<()> {
        if !shows_pointer(g, route) {
            return Ok(());
        }
        foxy_hands::ghost::glide(p.0, p.1, &self.cancel)
    }

    pub(super) fn marks(&self) -> Marks {
        let focus = self.scene.elements.iter().find(|e| e.focused).map(label);
        let bus = foxy_eyes::bus::running().then(foxy_eyes::bus::mark);
        Marks { print: self.scene.fingerprint(), bus, window: window_key(&self.scene), focus }
    }

    /// Lets the screen settle briefly (at most 300 ms) after an action and says what changed and how sure Foxy is.
    pub(super) fn observe(&mut self, before: &Marks, path: Path) -> String {
        let start = Instant::now();
        let mut changed = false;
        // Woken by the change bus when it runs; else read every 60 ms.
        match self.effect_events(before.bus, before.print, EFFECT_WAIT) {
            Some(Ok(c)) => changed = c,
            Some(Err(_)) => return "unverified: couldn't read the screen".into(),
            None => {}
        }
        while !changed && before.bus.is_none() && start.elapsed() < EFFECT_WAIT {
            std::thread::sleep(Duration::from_millis(60));
            if self.look().is_err() {
                return "unverified: couldn't read the screen".into();
            }
            if self.scene.fingerprint() != before.print {
                changed = true;
                break;
            }
        }
        self.host.debug(&format!("effect: changed {changed} after {} ms ({})", start.elapsed().as_millis(), if before.bus.is_some() { "events" } else { "polling" }));
        let window = (window_key(&self.scene) != before.window).then(|| self.scene.window_title.clone());
        let focus = self.scene.elements.iter().find(|e| e.focused).map(label).filter(|f| Some(f) != before.focus.as_ref());
        describe_effect(changed, window.as_deref(), focus.as_deref(), path)
    }

    /// Runs `act` with the real mouse and keyboard (see `foxy_hands::borrow`), with Foxy's window in front when
    /// `front`. An interrupted borrow is retried once the user is still (`retry`), up to three times.
    pub(super) fn borrowed<T>(&mut self, front: bool, what: &str, retry: bool, mut act: impl FnMut(&mut Run, &AtomicBool) -> Result<T>) -> Result<(T, Borrowed)> {
        let cancel = self.cancel.clone();
        let mut held_since: Option<Instant> = None;
        let mut attempt = 0;
        while attempt < BORROW_TRIES {
            attempt += 1;
            // Held or paused (the user talks to Foxy or took over): the real input waits, also between the pieces
            // of a long text and before a retry.
            self.wait_while_paused()?;
            let work = if front { self.work() } else { None };
            match foxy_hands::borrow(work, &cancel, |flag| act(self, flag)) {
                // The user holds Ctrl, Shift, Alt, Win or a button: borrowing now would turn Foxy's keys into their
                // shortcut. Ask them to let go and keep waiting (up to a minute), without using up a try.
                Err(e) if e.downcast_ref::<foxy_hands::HeldDown>().is_some() => {
                    let key = e.downcast_ref::<foxy_hands::HeldDown>().map_or("a key", |h| h.key);
                    let since = *held_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > HELD_WAIT {
                        bail!("you kept holding {key}, so I couldn't {what}; let go of it and ask me again");
                    }
                    self.host.debug(&format!("borrow {what}: the user holds {key}; waiting"));
                    self.host.say(&foxy_core::i18n::tf(foxy_core::i18n::Msg::ReleaseKey, &[("key", &key)]));
                    attempt -= 1;
                }
                Ok((v, info)) => {
                    self.host.debug(&format!(
                        "borrow {what}: waited {} ms for still hands, held the real input {} ms",
                        info.waited.as_millis(),
                        info.held.as_millis()
                    ));
                    if let Some(w) = info.opened {
                        self.desk().switch(w);
                    }
                    return Ok((v, info));
                }
                Err(e) if e.downcast_ref::<Interrupted>().is_some() && retry && attempt < BORROW_TRIES => {
                    self.host.debug(&format!("borrow {what}: interrupted by the user, retrying ({attempt})"));
                    self.host.say(foxy_core::i18n::t(foxy_core::i18n::Msg::MouseBusy));
                }
                Err(e) if e.downcast_ref::<Interrupted>().is_some() => {
                    bail!("you were using the mouse or keyboard, so I gave them back before finishing ({what}); check the screen and try again")
                }
                Err(e) => return Err(e),
            }
        }
        bail!("you kept using the mouse and keyboard, so I couldn't {what}; try again in a moment")
    }

    pub(super) fn shared_click(&mut self, el: Option<Element>, at: (i32, i32), what: &str, how: ClickHow) -> Result<String> {
        let ClickHow { button, count, mods, hold_ms } = how;
        let app = self.app();
        let route = if hold_ms > 0 { Route::Borrow } else { click_route(el.as_ref(), button, count, !mods.is_empty(), &self.desk().memory, &app) };
        let before = self.marks();
        if route == Route::Uia
            && let Some(e) = &el
        {
            let t = Instant::now();
            let result = if crate::learn::injected_noop(&app, e) { Ok("invoked".to_string()) } else { self.eyes.invoke(e) };
            match result {
                Ok(how) => {
                    self.host.debug(&format!("click {what}: UI Automation {how} in {} ms", t.elapsed().as_millis()));
                    self.desk().round_uia.push(e.runtime_id.clone());
                    crate::learn::uia_clicked(&app, e);
                    let seen = self.observe(&before, Path::Direct);
                    return Ok(format!("{how} {what} through UI Automation (your mouse untouched); {seen}"));
                }
                Err(err) if e.hidden => return Err(err),
                Err(err) => {
                    self.host.debug(&format!("click {what}: UI Automation failed ({err:#}), using the real mouse"));
                    self.desk().memory.stubborn.insert(e.runtime_id.clone());
                    crate::learn::uia_failed(&app, e);
                }
            }
        }
        // The real mouse: the point must still be right (the element may have moved, or scrolled away on a web
        // page), then Foxy's pointer glides there and clicks.
        let at = match el.as_ref().filter(|e| !e.hidden) {
            Some(e) => self.live_point(e, at)?,
            None => at,
        };
        let t = Instant::now();
        self.glide(Gesture::Click, Route::Borrow, at)?;
        foxy_hands::ghost::tap();
        let mods = mods.to_vec();
        let clicked = self.borrowed(true, &format!("click {what}"), true, |_, flag| {
            if hold_ms > 0 {
                foxy_hands::stroke::long_press(at.0, at.1, button, &mods, hold_ms, flag)
            } else {
                foxy_hands::click_now(at.0, at.1, button, count, &mods, flag)
            }
        });
        foxy_hands::ghost::release();
        let ((), info) = clicked?;
        self.host.debug(&format!("click {what}: real mouse at {},{} in {} ms", at.0, at.1, t.elapsed().as_millis()));
        if let Some(e) = el.as_ref().filter(|e| FIELD_ROLES.contains(&e.role.as_str())) {
            self.desk().last_field = Some(e.runtime_id.clone());
        }
        self.note_focus();
        let seen = self.observe(&before, Path::Input);
        Ok(format!("clicked {what} with the real mouse for {} ms (your pointer put back); {seen}", info.held.as_millis()))
    }

    /// Where to click an element with the real mouse now: it is re-read live (refusing when it moved or vanished
    /// since the screen was read), scrolled into view first when it is off screen (web pages), and clicked at the
    /// point UI Automation says is clickable when that lies inside it, else at its centre.
    fn live_point(&mut self, e: &Element, planned: (i32, i32)) -> Result<(i32, i32)> {
        if e.runtime_id.is_empty() {
            return Ok(planned);
        }
        let mut rect = match self.eyes.live_rect(e) {
            Ok(r) => r,
            Err(_) => bail!("skipped: {} is gone from the screen; look again and replan", label(e)),
        };
        if rect.is_none() && self.eyes.scroll_into_view(e).unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(250));
            rect = self.eyes.live_rect(e).ok().flatten();
            if let Some(r) = rect {
                self.host.debug(&format!("click: scrolled {} into view, now at {},{}", label(e), r.x, r.y));
                return Ok(self.eyes.clickable_point(e).ok().flatten().filter(|&(x, y)| r.contains(x, y)).unwrap_or(r.center()));
            }
        }
        let Some(now) = rect else {
            bail!("skipped: {} is off screen and couldn't be scrolled into view; scroll to it and look again", label(e))
        };
        if super::iou(now, e.rect) < 0.5 {
            bail!("skipped: {} moved since the screen was read (target changed); look again and replan", label(e));
        }
        let inside = |p: (i32, i32)| now.contains(p.0, p.1);
        Ok(if inside(planned) { planned } else { self.eyes.clickable_point(e).ok().flatten().filter(|&p| inside(p)).unwrap_or(now.center()) })
    }

    /// The field type_text goes to: the element given, else the field Foxy used last (if still on screen), else the
    /// focused one.
    fn typing_target(&self, el: Option<Element>) -> Option<Element> {
        el.or_else(|| {
            let last = self.desk.as_ref()?.last_field.clone()?;
            self.scene.elements.iter().find(|e| e.runtime_id == last).cloned()
        })
        .or_else(|| self.scene.elements.iter().find(|e| e.focused).cloned())
    }

    pub(super) fn shared_type(&mut self, text: &str, el: Option<Element>, how: TypeHow) -> Result<String> {
        let given = el.is_some();
        let target = self.typing_target(el);
        let password = target.as_ref().is_some_and(|t| t.password);
        let count = text.chars().count();
        let started = Instant::now();
        // What the field holds before: every later step compares with it, so nothing is ever typed twice.
        let readable = target.clone().filter(|t| !password && !t.runtime_id.is_empty());
        let before = readable.as_ref().and_then(|t| self.eyes.field_text(t).ok().flatten());
        if how.method != Method::Auto {
            return self.type_with_keyboard(text, target, given, how, before, started);
        }
        // 1. A classic edit box: EM_REPLACESEL, at its caret (or after its text when Foxy picks it by id).
        if !password && let Some(control) = self.text_control(target.as_ref(), given) {
            // A field Foxy hasn't touched yet gets the text after what it holds; one he clicked or pressed keys in
            // keeps its caret and selection (so "select all, then type" replaces).
            let touched = self.desk.as_ref().is_some_and(|d| d.last_control == Some(control));
            let at_end = given && !touched && !target.as_ref().is_some_and(|t| t.focused);
            let t = Instant::now();
            let sent = if how.submit { format!("{text}\n") } else { text.to_string() };
            match post::insert_text(control, &sent, at_end) {
                Ok(()) => {
                    self.host.debug(&format!("type: EM_REPLACESEL in {} ms", t.elapsed().as_millis()));
                    let desk = self.desk();
                    desk.last_control = Some(control);
                    desk.last_field = target.as_ref().map(|t| t.runtime_id.clone());
                    let checked = self.check_typed(text, readable.as_ref(), before.as_deref());
                    let enter = if how.submit { ", then Enter" } else { "" };
                    return Ok(format!("{checked} (straight into the field{enter}: your keyboard and mouse untouched)"));
                }
                Err(e) => self.host.debug(&format!("type: EM_REPLACESEL failed ({e:#})")),
            }
        }
        // 2. A UI Automation value, inserted at the caret (one line only: a value can't hold Enter's meaning).
        if let Some(t) = target.as_ref().filter(|t| !password && !t.hidden && !t.runtime_id.is_empty())
            && !text.contains(['\n', '\r'])
        {
            let t0 = Instant::now();
            let landed = match self.eyes.insert_text(t, text) {
                Ok(Inserted::Done) => true,
                Ok(Inserted::Other(now)) => {
                    // Reformatted (input masks) is fine; anything else is reported, never typed again.
                    match judge_typed(before.as_deref(), Some(&now), text) {
                        Typed::Exact | Typed::Reformatted => true,
                        _ => {
                            return Ok(format!(
                                "typed {count} characters, but the field shows \"{}\": check it and fix it if it is wrong (unverified)",
                                clip(&now, 160)
                            ));
                        }
                    }
                }
                Ok(Inserted::Unchanged) => {
                    self.host.debug("type: the field ignored its UI Automation value");
                    false
                }
                Err(e) => {
                    self.host.debug(&format!("type: UI Automation value failed ({e:#})"));
                    false
                }
            };
            if landed {
                self.host.debug(&format!("type: UI Automation value in {} ms", t0.elapsed().as_millis()));
                self.desk().last_field = Some(t.runtime_id.clone());
                let checked = self.check_typed(text, Some(t), before.as_deref());
                if how.submit {
                    self.enter_into(t)?;
                }
                let enter = if how.submit { ", then pressed Enter with the real keyboard" } else { "" };
                return Ok(format!("{checked} (through UI Automation{enter})"));
            }
        }
        self.type_with_keyboard(text, target, given, how, before, started)
    }

    /// Step 3, the real keyboard, with Foxy's window in front for the moments it takes: in short pieces, each borrow
    /// resuming where the last stopped, so the user's hand on the mouse never leaves the text half typed or typed
    /// twice. Before typing, the field is read again: text that landed late from an earlier route is not retyped.
    fn type_with_keyboard(
        &mut self,
        text: &str,
        target: Option<Element>,
        given: bool,
        how: TypeHow,
        before: Option<String>,
        started: Instant,
    ) -> Result<String> {
        let count = text.chars().count();
        let readable = target.clone().filter(|t| !t.password && !t.runtime_id.is_empty());
        if let Some(t) = &readable {
            let now = self.eyes.field_text(t).ok().flatten();
            match judge_typed(before.as_deref(), now.as_deref(), text) {
                Typed::Exact | Typed::Reformatted => {
                    self.host.debug("type: the text had landed late; not typing it again");
                    let checked = self.check_typed(text, Some(t), before.as_deref());
                    if how.submit {
                        self.enter_into(t)?;
                    }
                    return Ok(format!("{checked} (it arrived late through UI Automation; not typed again)"));
                }
                Typed::Doubled | Typed::Different(_) => {
                    let shows = now.as_deref().unwrap_or("");
                    return Ok(format!(
                        "the field changed to \"{}\" while typing; check it and fix it if it is wrong (unverified, not retyped)",
                        clip(shows, 160)
                    ));
                }
                Typed::Unchanged | Typed::Unknown => {}
            }
        }
        // Click into the field first only when Foxy picked it by id and it doesn't have the focus yet.
        let focused = target.as_ref().is_some_and(|t| t.focused || self.eyes.has_focus(t).unwrap_or(false));
        let click_at = match target.as_ref().filter(|t| given && !focused && !t.hidden && !t.rect.is_empty()) {
            Some(t) => Some(self.live_point(t, t.rect.center())?),
            None => None,
        };
        let lines = text.trim_end_matches(['\n', '\r']).contains(['\n', '\r']);
        let web = enter_sends(&self.app());
        let shift_enter = lines && web;
        // In web pages the Tab key moves the focus out of the field: text with tabs is pasted there (or, typed with
        // keys only, its tabs go in as characters).
        let tabs = web && text.contains('\t');
        let keys_only = how.method == Method::Keys;
        let whole = how.paste || lines || tabs || how.method == Method::Scancodes;
        let total = count;
        let done = AtomicUsize::new(0);
        let mut clicked = false;
        let mut pasted = false;
        let mut held = Duration::ZERO;
        if let Some(p) = click_at {
            self.glide(Gesture::TypeClickingField, Route::Borrow, p)?;
        }
        let chars: Vec<char> = text.chars().collect();
        while done.load(Ordering::SeqCst) < total {
            let r = self.borrowed(true, "type", true, |run, flag| {
                let from = done.load(Ordering::SeqCst);
                if let Some((x, y)) = click_at.filter(|_| !clicked) {
                    foxy_hands::ghost::tap();
                    foxy_hands::click_now(x, y, Button::Left, 1, &[], flag)?;
                    clicked = true;
                    std::thread::sleep(Duration::from_millis(80));
                } else if let Some(t) = target.as_ref().filter(|_| from > 0) {
                    // Resuming after the user's window had the front: some windows don't give the focus back to
                    // the field they had, and the keys would go nowhere. Focusing (not clicking) keeps the caret
                    // where the text stopped.
                    if !run.eyes.has_focus(t).unwrap_or(true) {
                        let _ = run.eyes.focus(t);
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    // Keys sent while the field had lost the focus went nowhere: when the field holds exactly the
                    // start of the text, go on from there (never from further back, so nothing is typed twice).
                    if let (Some(r), Some(b)) = (readable.as_ref(), before.as_deref())
                        && !chars.contains(&'\r')
                        && let Some(k) = run.eyes.field_text(r).ok().flatten().and_then(|now| landed(b, &now, &chars))
                        && k < from
                    {
                        run.host.debug(&format!("type: only {k} of {from} characters reached the field; going on from {k}"));
                        done.store(k, Ordering::SeqCst);
                    }
                }
                let from = done.load(Ordering::SeqCst);
                let to = if whole { total } else { (from + TYPE_PIECE).min(total) };
                let piece: String = chars[from..to].iter().collect();
                let front = run.key_window()?;
                if how.method == Method::Scancodes {
                    foxy_hands::type_scancodes(Some(front), &piece, flag)?;
                    done.fetch_add(to - from, Ordering::SeqCst);
                    return Ok(());
                }
                let local = AtomicUsize::new(0);
                let typing = foxy_hands::Typing {
                    paste: !keys_only && (how.paste || lines || tabs),
                    no_paste: keys_only,
                    shift_enter,
                    tab_char: tabs,
                    done: Some(&local),
                };
                let r = foxy_hands::type_resumable(front, &piece, typing, flag);
                done.fetch_add(local.load(Ordering::SeqCst), Ordering::SeqCst);
                pasted |= *r.as_ref().unwrap_or(&false);
                r.map(|_| ())
            });
            if click_at.is_some() {
                foxy_hands::ghost::release();
            }
            held += r?.1.held;
        }
        if let Some(t) = &target {
            self.desk().last_field = Some(t.runtime_id.clone());
        }
        self.host.debug(&format!(
            "type: real keyboard, {total} chars{} in {} ms (held {} ms)",
            if pasted { " pasted" } else { "" },
            started.elapsed().as_millis(),
            held.as_millis()
        ));
        let checked = self.check_typed(text, readable.as_ref(), before.as_deref());
        if how.submit {
            match &readable {
                Some(t) if checked.contains("twice") => return Ok(format!("{checked}; Enter NOT pressed: fix the field first ({})", label(t))),
                _ => {
                    self.borrowed(true, "press Enter", true, |run, flag| foxy_hands::press_keys_into(run.key_window()?, "enter", flag))?;
                }
            }
        }
        let how_typed = if pasted { "pasted" } else { "typed" };
        let enter = if how.submit { ", then Enter" } else { "" };
        Ok(format!("{checked} ({how_typed} with the real keyboard in {} ms{enter}; your window came back after)", held.as_millis()))
    }
}

/// Pure: may keys meant for working window `work` go to `front`? Only to that window, or to another window of the
/// same process (a dialog it opened); never to a window of another app, nor when nothing is in front.
pub(super) fn keys_may_go(work: isize, front: isize, pid: impl Fn(isize) -> u32) -> bool {
    front != 0 && (front == work || (pid(front) != 0 && pid(front) == pid(work)))
}

impl Run<'_> {
    /// Presses Enter in a field after its text has landed (real keyboard, the field focused through UIA first).
    fn enter_into(&mut self, field: &Element) -> Result<()> {
        let field = field.clone();
        self.borrowed(true, "press Enter", true, |run, flag| {
            let _ = run.eyes.focus(&field);
            foxy_hands::press_keys_into(run.key_window()?, "enter", flag)
        })
        .map(|_| ())
    }

    /// Reads the field back live (any length, also multi-line) and says how sure the typing is.
    pub(super) fn check_typed(&mut self, text: &str, field: Option<&Element>, before: Option<&str>) -> String {
        let typed = format!("typed {} characters", text.chars().count());
        let Some(f) = field else {
            return self.verify_typed(text, None);
        };
        if f.password {
            return format!("{typed} (unverified: a password field can't be read back)");
        }
        std::thread::sleep(Duration::from_millis(40));
        let now = self.eyes.field_text(f).ok().flatten();
        match judge_typed(before, now.as_deref(), text) {
            Typed::Exact => format!("{typed}; verified: the field now holds it exactly"),
            Typed::Reformatted => format!("{typed}; verified: the field holds it (reformatted by the app: \"{}\")", clip(now.as_deref().unwrap_or(""), 120)),
            Typed::Doubled => format!("{typed}, but the field now holds it twice: fix it (select it and type again) before going on"),
            Typed::Unchanged => format!("{typed}, but the field didn't change: check where the text went (unverified)"),
            Typed::Different(v) => format!("{typed}, but the field shows \"{}\": check it and fix it if it is wrong (unverified)", clip(&v, 160)),
            Typed::Unknown => self.verify_typed(text, Some(f)),
        }
    }

    /// The classic edit control to type into, if any: the element's own window, else (no id given) the control
    /// Foxy typed into last or the one with the focus in Foxy's window.
    fn text_control(&mut self, target: Option<&Element>, given: bool) -> Option<isize> {
        let is_text = |h: isize| h != 0 && post::is_text_control(&post::class_of(h));
        if let Some(t) = target {
            let own = self.eyes.native_window(t);
            if is_text(own) {
                return Some(own);
            }
            if given {
                return None;
            }
        }
        let work = self.work()?;
        let last = self.desk.as_ref().and_then(|d| d.last_control).filter(|&c| foxy_hands::is_window(c) && is_text(c));
        last.or_else(|| post::focused_control(work).filter(|&c| is_text(c)))
    }

    /// After real input in Foxy's window: the classic control that has its focus now gets the next posted keys
    /// and keeps its caret for typing.
    fn note_focus(&mut self) {
        if let Some(c) = self.work().and_then(post::focused_control) {
            self.desk().last_control = Some(c);
        }
    }

    pub(super) fn shared_keys(&mut self, keys: &str) -> Result<String> {
        let kind = foxy_hands::key_kind(keys)?;
        let app = self.app();
        let control = self.work().and_then(|w| {
            let last = self.desk.as_ref().and_then(|d| d.last_control).filter(|&c| foxy_hands::is_window(c));
            last.or_else(|| post::focused_control(w))
        });
        let class = control.map(post::class_of);
        let route = keys_route(&kind, class.as_deref(), &self.desk().memory, &app);
        let before = self.marks();
        if route == Route::Message
            && let (Some(c), KeyKind::Plain(plain)) = (control, &kind)
        {
            let t = Instant::now();
            match post::post_keys(c, plain) {
                Ok(()) => {
                    self.host.debug(&format!("keys {keys}: posted to {} in {} ms", class.unwrap_or_default(), t.elapsed().as_millis()));
                    let seen = self.observe(&before, Path::Direct);
                    return Ok(format!("pressed {keys}, sent straight to the window (your keyboard untouched); {seen}"));
                }
                Err(e) => {
                    self.host.debug(&format!("keys {keys}: posting failed ({e:#})"));
                    self.desk().memory.fail(&app, Act::Keys, Route::Message);
                }
            }
        }
        let front = route != Route::BorrowGlobal;
        // A single combo is all or nothing, so it can be retried; a sequence may have been half pressed.
        let retry = keys.split_whitespace().count() == 1;
        let ((), info) = self.borrowed(front, &format!("press {keys}"), retry, |run, flag| match run.work().filter(|_| front) {
            Some(_) => foxy_hands::press_keys_into(run.key_window()?, keys, flag),
            None => foxy_hands::press_keys(keys, flag),
        })?;
        self.note_focus();
        let seen = self.observe(&before, Path::Input);
        Ok(format!("pressed {keys} with the real keyboard for {} ms; {seen}", info.held.as_millis()))
    }

    pub(super) fn shared_scroll(&mut self, el: Option<Element>, rect: Rect, amount: i32) -> Result<String> {
        let (x, y) = rect.center();
        match self.eyes.scroll(el.as_ref(), amount) {
            Ok((before, after)) if (after - before).abs() > 0.001 => {
                return Ok(format!("scrolled {amount} through UI Automation (verified: the view moved from {before:.0}% to {after:.0}%)"));
            }
            Ok((_, at)) if (amount > 0 && at >= 99.99) || (amount < 0 && at <= 0.01) => {
                return Ok(format!("already at the {} (verified: nothing more to scroll)", if amount > 0 { "bottom" } else { "top" }));
            }
            Ok(_) => self.host.debug("scroll: UI Automation didn't move the view"),
            Err(e) => self.host.debug(&format!("scroll: no UI Automation ({e:#})")),
        }
        let before = self.marks();
        if let Some(work) = self.work()
            && foxy_hands::post::post_wheel(work, x, y, amount).is_ok()
        {
            let seen = self.observe(&before, Path::Direct);
            if seen.starts_with("verified") {
                return Ok(format!("scrolled {amount} with wheel messages (your mouse untouched); {seen}"));
            }
        }
        // The real wheel turns where the pointer is: only now does Foxy's pointer show.
        self.glide(Gesture::Scroll, Route::Borrow, (x, y))?;
        let r = self.borrowed(true, "scroll", true, |_, flag| foxy_hands::scroll_now(x, y, amount, flag));
        foxy_hands::ghost::release();
        let ((), info) = r?;
        let seen = self.observe(&before, Path::Input);
        Ok(format!("scrolled {amount} with the real wheel for {} ms; {seen}", info.held.as_millis()))
    }

    pub(super) fn shared_focus(&mut self, title: &str) -> Result<String> {
        let (h, full) = foxy_hands::find_window(title)?;
        foxy_hands::show_in_background(h);
        self.desk().switch(h);
        self.look()?;
        Ok(format!("now working in \"{full}\" (verified; it stays behind the user's window, Foxy acts on it directly)"))
    }

    pub(super) fn shared_launch(&mut self, name: &str) -> Result<String> {
        const EXISTING_WINDOW_WAIT: Duration = Duration::from_millis(1500);
        let known = foxy_hands::top_windows();
        let front = foxy_hands::foreground_top();
        let front_title = self.scene.window_title.clone();
        let done = foxy_hands::launch(name)?;
        let started = Instant::now();
        std::thread::sleep(Duration::from_millis(250));
        while started.elapsed() < LAUNCH_WAIT {
            if self.cancelled() {
                return Err(foxy_hands::Cancelled.into());
            }
            let now = foxy_hands::foreground_top();
            let mine = now != 0 && foxy_hands::window_process_id(now) == std::process::id();
            let fresh = foxy_hands::top_windows().into_iter().find(|h| !known.contains(h));
            // A new window wins. A window that already existed coming to the front is the app's (a single-instance
            // app reusing its window) only when no new one turns up for a while: right away it is as likely the
            // user switching windows, and acting there would type into the user's window.
            let switched = now != front && !mine && now != 0;
            let target = if switched && !known.contains(&now) {
                Some(now)
            } else if fresh.is_some() {
                fresh
            } else {
                (switched && started.elapsed() > EXISTING_WINDOW_WAIT).then_some(now)
            };
            if let Some(w) = target {
                self.desk().switch(w);
                self.look()?;
                return Ok(format!("{done} (verified: now working in \"{}\")", clip(&self.scene.window_title, 60)));
            }
            if now == front && !mine && self.work() == Some(now) && self.look().is_ok() && self.scene.window_title != front_title {
                return Ok(format!("{done} (verified: the window now shows \"{}\")", clip(&self.scene.window_title, 60)));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(format!("{done}; no new window came up yet (it may still be starting: wait, or check the screen)"))
    }

    /// Arrow keys for a slider UI Automation can't set, with the real keyboard for a moment.
    pub(super) fn shared_slider_keys(&mut self, el: &Element, combo: &str) -> Result<()> {
        let field = el.clone();
        let combo = combo.to_string();
        self.borrowed(true, "move the slider", false, |run, flag| {
            run.eyes.focus(&field)?;
            foxy_hands::press_keys_into(run.key_window()?, &combo, flag)
        })
        .map(|_| ())
    }

    /// The window of the next look: Foxy's own (see [`Desk::current`]).
    pub(super) fn shared_window(&mut self) -> Option<isize> {
        self.desk.as_mut()?.current()
    }

    pub(super) fn shared_looked(&mut self) {
        let w = self.eyes.window();
        if let Some(d) = self.desk.as_mut()
            && d.work().is_none()
        {
            d.set(w);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys_go_only_to_foxys_window_or_its_own_dialog() {
        let pid = |w: isize| match w {
            0x10 | 0x11 => 7, // Calculator and a dialog it opened
            0x20 => 9,        // the user's editor
            _ => 0,
        };
        assert!(super::keys_may_go(0x10, 0x10, pid));
        assert!(super::keys_may_go(0x10, 0x11, pid), "a dialog of the same app");
        assert!(!super::keys_may_go(0x10, 0x20, pid), "the user's window came to the front");
        assert!(!super::keys_may_go(0x10, 0, pid), "nothing in front");
        assert!(!super::keys_may_go(0x10, 0x30, pid), "a window whose process is unknown");
    }

    use super::*;

    fn el(role: &str) -> Element {
        Element { id: 1, role: role.into(), name: "x".into(), runtime_id: "42.1".into(), rect: Rect::new(0, 0, 10, 10), enabled: true, ..Default::default() }
    }

    #[test]
    fn clicks_avoid_the_mouse_when_ui_automation_can() {
        let m = Memory::default();
        assert_eq!(click_route(Some(&el("button")), Button::Left, 1, false, &m, "calc"), Route::Uia);
        assert_eq!(click_route(Some(&el("listitem")), Button::Left, 1, false, &m, "calc"), Route::Uia);
        assert_eq!(click_route(Some(&el("edit")), Button::Left, 1, false, &m, "calc"), Route::Borrow, "a field needs the caret");
        assert_eq!(click_route(Some(&el("button")), Button::Right, 1, false, &m, "calc"), Route::Borrow);
        assert_eq!(click_route(Some(&el("button")), Button::Left, 2, false, &m, "calc"), Route::Borrow);
        assert_eq!(click_route(Some(&el("link")), Button::Left, 1, true, &m, "chrome"), Route::Borrow, "ctrl+click");
        assert_eq!(click_route(None, Button::Left, 1, false, &m, "calc"), Route::Borrow, "an x,y point");
        let hidden = Element { hidden: true, ..el("slider") };
        assert_eq!(click_route(Some(&hidden), Button::Left, 1, false, &m, "chrome"), Route::Uia, "no area: UIA only");
    }

    #[test]
    fn memory_sends_stubborn_elements_and_apps_to_the_mouse() {
        let mut m = Memory::default();
        m.stubborn.insert("42.1".into());
        assert_eq!(click_route(Some(&el("button")), Button::Left, 1, false, &m, "calc"), Route::Borrow);
        let other = Element { runtime_id: "7".into(), ..el("button") };
        assert_eq!(click_route(Some(&other), Button::Left, 1, false, &m, "calc"), Route::Uia);
        m.fail("calc", Act::Click, Route::Uia);
        assert_eq!(click_route(Some(&other), Button::Left, 1, false, &m, "calc"), Route::Borrow);
        assert_eq!(click_route(Some(&other), Button::Left, 1, false, &m, "notepad"), Route::Uia, "per app");
    }

    #[test]
    fn keys_go_by_message_when_a_classic_control_takes_them() {
        let mut m = Memory::default();
        let plain = KeyKind::Plain(vec![(0x0D, false)]);
        assert_eq!(keys_route(&plain, Some("Edit"), &m, "notepad"), Route::Message);
        assert_eq!(keys_route(&plain, Some("Chrome_RenderWidgetHostHWND"), &m, "chrome"), Route::Borrow);
        assert_eq!(keys_route(&plain, None, &m, "calc"), Route::Borrow);
        assert_eq!(keys_route(&KeyKind::Shortcut, Some("Edit"), &m, "notepad"), Route::Borrow);
        assert_eq!(keys_route(&KeyKind::Global, None, &m, "x"), Route::BorrowGlobal);
        m.fail("notepad", Act::Keys, Route::Message);
        assert_eq!(keys_route(&plain, Some("Edit"), &m, "notepad"), Route::Borrow, "posting failed here before");
    }

    #[test]
    fn a_final_line_break_or_submit_presses_enter_after_the_text() {
        assert_eq!(split_submit("lofi", false), ("lofi".into(), false, false));
        assert_eq!(split_submit("lofi\n", false), ("lofi".into(), true, false));
        assert_eq!(split_submit("lofi\r\n", false), ("lofi".into(), true, false));
        assert_eq!(split_submit("lofi", true), ("lofi".into(), true, false));
        assert_eq!(split_submit("a\nb", false), ("a\nb".into(), false, false), "a line break inside is a new line");
        assert_eq!(split_submit("a\nb\n", false), ("a\nb".into(), true, false));
        // A model that escaped twice sends a literal backslash-n at the end: that is Enter, said so in the result.
        assert_eq!(split_submit("hello\\n", false), ("hello".into(), true, true));
        // Literal backslash-n inside text (code, paths) is typed as is.
        assert_eq!(split_submit("printf(\"a\\nb\")", false), ("printf(\"a\\nb\")".into(), false, false));
        assert_eq!(split_submit("C:\\\\n", false), ("C:\\\\n".into(), false, false), "an escaped backslash before n");
    }

    #[test]
    fn typing_is_judged_by_what_the_field_holds() {
        assert_eq!(judge_typed(Some(""), Some("hello"), "hello"), Typed::Exact);
        assert_eq!(judge_typed(Some("a "), Some("a hello"), "hello"), Typed::Exact);
        assert_eq!(judge_typed(Some(""), Some("hellohello"), "hello"), Typed::Doubled, "typed twice");
        assert_eq!(judge_typed(Some("x"), Some("x"), "hello"), Typed::Unchanged);
        assert_eq!(judge_typed(Some(""), Some("hel"), "hello"), Typed::Different("hel".into()));
        assert_eq!(judge_typed(Some(""), Some("06 12 34 56 78"), "0612345678"), Typed::Reformatted, "an input mask");
        assert_eq!(judge_typed(Some(""), Some("line1\r\nline2"), "line1\nline2"), Typed::Exact, "line endings");
        assert_eq!(judge_typed(None, Some("hello"), "hello"), Typed::Exact, "unknown before: once is right");
        assert_eq!(judge_typed(Some(""), None, "hello"), Typed::Unknown);
        assert_eq!(judge_typed(Some("hello"), Some("hello hello"), "hello"), Typed::Exact, "the same word was there before");
        assert_eq!(judge_typed(Some(""), Some("hello world"), "hello"), Typed::Exact, "autocomplete added a suggestion");
        assert_eq!(judge_typed(Some(""), Some("line one\n\nline two"), "line one\nline two"), Typed::Exact, "a rich editor's paragraph breaks");
        assert_eq!(judge_typed(Some(""), Some("line oneline two"), "line one\nline two"), Typed::Reformatted, "a lost line break is not exact");
    }

    #[test]
    fn typing_resumes_only_from_exactly_what_landed() {
        let text: Vec<char> = "hello world".chars().collect();
        assert_eq!(landed("", "hello", &text), Some(5), "the rest went nowhere");
        assert_eq!(landed("x ", "x hello wor", &text), Some(9));
        assert_eq!(landed("", "", &text), Some(0));
        assert_eq!(landed("", "helo", &text), None, "a dropped letter is not a clean start");
        assert_eq!(landed("x", "hello", &text), None, "the old text changed");
        assert_eq!(landed("", "hello world!", &text), None, "more than the text");
    }

    #[test]
    fn new_lines_are_shift_enter_where_enter_sends() {
        for app in ["msedge.exe", "chrome.exe", "Discord.exe", "slack.exe", "ms-teams.exe", "WhatsApp.exe"] {
            assert!(enter_sends(app), "{app}");
        }
        for app in ["notepad.exe", "WINWORD.EXE", "EXCEL.EXE", "mspaint.exe", ""] {
            assert!(!enter_sends(app), "{app}");
        }
    }

    #[test]
    fn results_say_how_sure_foxy_is() {
        assert_eq!(describe_effect(true, Some("Enregistrer sous"), None, Path::Direct), "verified: now in window \"Enregistrer sous\"");
        assert_eq!(
            describe_effect(true, Some("Enregistrer sous"), None, Path::Input),
            "unverified (synthetic input; screen changed: now in window \"Enregistrer sous\")"
        );
        assert_eq!(describe_effect(true, None, Some("\"Nom\""), Path::Direct), "verified: focus now on \"Nom\"");
        assert!(describe_effect(false, None, None, Path::Direct).starts_with("unasserted"));
        assert!(describe_effect(false, None, None, Path::Input).starts_with("unverified"));
    }

    #[test]
    fn a_new_desk_follows_nothing_yet() {
        let mut d = Desk::new();
        assert_eq!(d.current(), None);
        d.switch(0);
        assert_eq!(d.work(), None);
        d.set(0x1);
        assert_eq!(d.current(), None, "a handle that is not a window is dropped");
    }
}
