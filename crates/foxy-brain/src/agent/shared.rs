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
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use foxy_core::{Element, Rect, clip, presence};
use foxy_eyes::Inserted;
use foxy_hands::{Borrowed, Button, Interrupted, KeyKind, Modifier, post};

use super::{LAUNCH_WAIT, Run, label, window_key};

/// Tries of a borrow the user keeps interrupting.
const BORROW_TRIES: usize = 3;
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
    let refused = memory.stubborn.contains(&el.runtime_id) || memory.failed(app, Act::Click, Route::Uia);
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

/// Text for a UI Automation value: the text without a final "\n" (which presses Enter), or None when it holds other
/// line breaks (a value can't press Enter in the middle).
pub(super) fn value_text(text: &str) -> Option<(&str, bool)> {
    let (body, enter) = match text.strip_suffix('\n') {
        Some(head) => (head.strip_suffix('\r').unwrap_or(head), true),
        None => (text, false),
    };
    (!body.contains(['\n', '\r'])).then_some((body, enter))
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

    fn desk(&mut self) -> &mut Desk {
        self.desk.get_or_insert_with(Desk::new)
    }

    /// Foxy's own pointer glides to `p` (150-350 ms); the user's pointer stays where it is.
    fn glide(&self, p: (i32, i32)) -> Result<()> {
        foxy_hands::ghost::glide(p.0, p.1, &self.cancel)
    }

    /// The glide starts, but the action doesn't wait for it: for actions that don't use the real pointer (UI
    /// Automation, window messages), where it is only there to show where Foxy works.
    fn glide_along(&self, p: (i32, i32)) {
        let _ = foxy_core::ghost::glide_to(p);
    }

    pub(super) fn marks(&self) -> Marks {
        let focus = self.scene.elements.iter().find(|e| e.focused).map(label);
        Marks { print: self.scene.fingerprint(), window: window_key(&self.scene), focus }
    }

    /// Lets the screen settle briefly (at most 300 ms) after an action and says what changed and how sure Foxy is.
    pub(super) fn observe(&mut self, before: &Marks, path: Path) -> String {
        let start = Instant::now();
        let mut changed = false;
        while start.elapsed() < EFFECT_WAIT {
            std::thread::sleep(Duration::from_millis(60));
            if self.look().is_err() {
                return "unverified: couldn't read the screen".into();
            }
            if self.scene.fingerprint() != before.print {
                changed = true;
                break;
            }
        }
        let window = (window_key(&self.scene) != before.window).then(|| self.scene.window_title.clone());
        let focus = self.scene.elements.iter().find(|e| e.focused).map(label).filter(|f| Some(f) != before.focus.as_ref());
        describe_effect(changed, window.as_deref(), focus.as_deref(), path)
    }

    /// Runs `act` with the real mouse and keyboard (see `foxy_hands::borrow`), with Foxy's window in front when
    /// `front`. An interrupted borrow is retried once the user is still (`retry`), up to three times.
    fn borrowed<T>(&mut self, front: bool, what: &str, retry: bool, mut act: impl FnMut(&mut Run, &AtomicBool) -> Result<T>) -> Result<(T, Borrowed)> {
        let cancel = self.cancel.clone();
        for attempt in 1..=BORROW_TRIES {
            let work = if front { self.work() } else { None };
            match foxy_hands::borrow(work, &cancel, |flag| act(self, flag)) {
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

    pub(super) fn shared_click(&mut self, el: Option<Element>, at: (i32, i32), what: &str, button: Button, count: u8, mods: &[Modifier]) -> Result<String> {
        let app = self.app();
        let route = click_route(el.as_ref(), button, count, !mods.is_empty(), &self.desk().memory, &app);
        if el.as_ref().is_some_and(|e| !e.hidden) {
            if matches!(route, Route::Uia | Route::Message) {
                self.glide_along(at);
            } else {
                self.glide(at)?;
            }
        }
        let before = self.marks();
        if route == Route::Uia
            && let Some(e) = &el
        {
            let t = Instant::now();
            match self.eyes.invoke(e) {
                Ok(how) => {
                    foxy_hands::ghost::tap();
                    self.host.debug(&format!("click {what}: UI Automation {how} in {} ms", t.elapsed().as_millis()));
                    self.desk().round_uia.push(e.runtime_id.clone());
                    let seen = self.observe(&before, Path::Direct);
                    return Ok(format!("{how} {what} through UI Automation (your mouse untouched); {seen}"));
                }
                Err(err) if e.hidden => return Err(err),
                Err(err) => {
                    self.host.debug(&format!("click {what}: UI Automation failed ({err:#}), using the real mouse"));
                    self.desk().memory.stubborn.insert(e.runtime_id.clone());
                }
            }
        }
        foxy_hands::ghost::tap();
        let mods = mods.to_vec();
        let ((), info) = self.borrowed(true, &format!("click {what}"), true, |_, flag| foxy_hands::click_now(at.0, at.1, button, count, &mods, flag))?;
        if let Some(e) = el.as_ref().filter(|e| FIELD_ROLES.contains(&e.role.as_str())) {
            self.desk().last_field = Some(e.runtime_id.clone());
        }
        self.note_focus();
        let seen = self.observe(&before, Path::Input);
        Ok(format!("clicked {what} with the real mouse for {} ms (your pointer put back); {seen}", info.held.as_millis()))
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

    pub(super) fn shared_type(&mut self, text: &str, el: Option<Element>, paste: bool) -> Result<String> {
        let given = el.is_some();
        let target = self.typing_target(el);
        if let Some(t) = target.as_ref().filter(|t| !t.hidden && !t.rect.is_empty()) {
            self.glide_along(t.rect.center());
        }
        let password = target.as_ref().is_some_and(|t| t.password);
        let count = text.chars().count();
        // 1. A classic edit box: EM_REPLACESEL, at its caret (or after its text when Foxy picks it by id).
        if !password && let Some(control) = self.text_control(target.as_ref(), given) {
            // A field Foxy hasn't touched yet gets the text after what it holds; one he clicked or pressed keys in
            // keeps its caret and selection (so "select all, then type" replaces).
            let touched = self.desk.as_ref().is_some_and(|d| d.last_control == Some(control));
            let at_end = given && !touched && !target.as_ref().is_some_and(|t| t.focused);
            let t = Instant::now();
            match post::insert_text(control, text, at_end) {
                Ok(()) => {
                    self.host.debug(&format!("type: EM_REPLACESEL in {} ms", t.elapsed().as_millis()));
                    let desk = self.desk();
                    desk.last_control = Some(control);
                    desk.last_field = target.as_ref().map(|t| t.runtime_id.clone());
                    let checked = self.verify_typed(text, target.as_ref());
                    return Ok(format!("{checked} (straight into the field: your keyboard and mouse untouched)"));
                }
                Err(e) => self.host.debug(&format!("type: EM_REPLACESEL failed ({e:#})")),
            }
        }
        // 2. A UI Automation value, inserted at the caret.
        if let Some(t) = target.as_ref().filter(|t| !password && !t.hidden && !t.runtime_id.is_empty())
            && let Some((body, enter)) = value_text(text)
        {
            let started = Instant::now();
            match self.eyes.insert_text(t, body) {
                Ok(Inserted::Done) => {
                    self.host.debug(&format!("type: UI Automation value in {} ms", started.elapsed().as_millis()));
                    self.desk().last_field = Some(t.runtime_id.clone());
                    if enter {
                        let field = t.clone();
                        self.borrowed(true, "press Enter", true, |run, flag| {
                            let _ = run.eyes.focus(&field);
                            foxy_hands::press_keys("enter", flag)
                        })?;
                    }
                    let checked = self.verify_typed(body, Some(t));
                    let enter = if enter { ", then pressed Enter with the real keyboard" } else { "" };
                    return Ok(format!("{checked} (through UI Automation{enter})"));
                }
                Ok(Inserted::Other(now)) => {
                    return Ok(format!(
                        "typed {count} characters, but the field shows \"{}\": check it and fix it if it is wrong (unverified)",
                        clip(&now, 160)
                    ));
                }
                Ok(Inserted::Unchanged) => self.host.debug("type: the field ignored its UI Automation value"),
                Err(e) => self.host.debug(&format!("type: UI Automation value failed ({e:#})")),
            }
        }
        // 3. The real keyboard, with Foxy's window in front for the moment it takes.
        let click_at = target.as_ref().filter(|t| given && !t.hidden && !t.rect.is_empty()).map(|t| t.rect.center());
        let typed = |_: &mut Run, flag: &AtomicBool| -> Result<bool> {
            if let Some((x, y)) = click_at {
                foxy_hands::click_now(x, y, Button::Left, 1, &[], flag)?;
                std::thread::sleep(Duration::from_millis(60));
            }
            foxy_hands::type_text_into_with(foxy_hands::foreground_top(), text, paste, flag)
        };
        let (pasted, info) = self.borrowed(true, "type", false, typed)?;
        if let Some(t) = &target {
            self.desk().last_field = Some(t.runtime_id.clone());
        }
        let checked = self.verify_typed(text, target.as_ref());
        let how = if pasted { "pasted" } else { "typed" };
        Ok(format!("{checked} ({how} with the real keyboard in {} ms; your window came back after)", info.held.as_millis()))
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
            Some(_) => foxy_hands::press_keys_into(foxy_hands::foreground_top(), keys, flag),
            None => foxy_hands::press_keys(keys, flag),
        })?;
        self.note_focus();
        let seen = self.observe(&before, Path::Input);
        Ok(format!("pressed {keys} with the real keyboard for {} ms; {seen}", info.held.as_millis()))
    }

    pub(super) fn shared_scroll(&mut self, el: Option<Element>, rect: Rect, amount: i32) -> Result<String> {
        let (x, y) = rect.center();
        self.glide_along((x, y));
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
        let ((), info) = self.borrowed(true, "scroll", true, |_, flag| foxy_hands::scroll_now(x, y, amount, flag))?;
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
            let target = if now != front && !mine { Some(now) } else { fresh };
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
            foxy_hands::press_keys(&combo, flag)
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
    fn values_take_text_with_at_most_a_final_enter() {
        assert_eq!(value_text("lofi"), Some(("lofi", false)));
        assert_eq!(value_text("lofi\n"), Some(("lofi", true)));
        assert_eq!(value_text("a\nb"), None);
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
