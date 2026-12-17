//! Connecting a model provider, shared by Settings › Model and the welcome window.
//!
//! Two views. The **list**: every provider with its badge, name and how you connect (browser sign-in, API key, on
//! this PC, custom URL), grouped and scrollable. The **detail** of one provider: sign in with the browser, or
//! "Get a key" (opens the key page, then watches the clipboard for at most 3 minutes and only for text shaped like
//! that provider's keys, and fills it in), or the local server's state, or URL + key + API style for a custom
//! endpoint; then the model, picked from the endpoint's own list (friendly names, a recommended default) with a
//! status line. Typed or fetched keys live only in the masked key field until the window saves them.

use std::time::{Duration, Instant};

use foxy_core::i18n::{self, Msg, t, tf};
use foxy_core::providers::{self, Auth, Group, PROVIDERS, Provider, STYLES};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_LEFT, DT_RIGHT};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SendMessageW, SetTimer};

use crate::settings::{ACCENT_TEXT, Btn, Chrome, F, Glyph, Item, Tone, edit_text, models_note, next_probe, rect, reveal, set_cue, set_text};
use crate::{FaceEvent, ModelList, Secret, Settings, ui, win};

/// WM_TIMER id for the countdown while Foxy waits for the browser or the clipboard.
pub(crate) const TIMER: usize = 0xF0C5;
/// How long the clipboard is watched after "Get a key".
const CLIPBOARD_WAIT: Duration = Duration::from_secs(180);
/// How long the browser sign-in may take (the app gives up at 2 minutes; a little slack for its answer).
const BROWSER_WAIT: Duration = Duration::from_secs(125);

/// What a click in the connect area means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CHot {
    /// A provider in the list.
    Provider(usize),
    /// Back to the list.
    Change,
    SignIn,
    /// Stop waiting for the browser or the clipboard.
    StopWait,
    GetKey,
    Reveal,
    /// Open the model list.
    Drop,
    Row(usize),
    Style(usize),
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Browser(u32),
    Clipboard,
}

struct Wait {
    what: Waiting,
    until: Instant,
}

struct DropList {
    filter: String,
    sel: Option<usize>,
    first: usize,
}

/// One line of the provider list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Header(Group),
    Provider(usize),
}

fn entries() -> Vec<Entry> {
    let mut out = Vec::new();
    let mut last = None;
    for (i, p) in PROVIDERS.iter().enumerate() {
        if last != Some(p.group) {
            out.push(Entry::Header(p.group));
            last = Some(p.group);
        }
        out.push(Entry::Provider(i));
    }
    out
}

/// Models matching what is typed (id or friendly name, case-insensitive), in the list's order.
pub(crate) fn filter_models(all: &[String], query: &str) -> Vec<String> {
    let q = query.trim().to_lowercase();
    all.iter()
        .filter(|m| q.is_empty() || m.to_lowercase().contains(&q) || providers::friendly(m).to_lowercase().contains(&q))
        .cloned()
        .collect()
}

/// How a model reads in the list: its friendly name and id, and whether it is the recommended one.
pub(crate) fn model_row(id: &str, recommended: bool) -> String {
    let name = providers::friendly(id);
    let mut row = if name == id { id.to_string() } else { format!("{name}  ·  {id}") };
    if recommended {
        row.push_str("  — ");
        row.push_str(t(Msg::Recommended));
    }
    row
}

/// "2:41"
pub(crate) fn clock(left: Duration) -> String {
    let s = left.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

pub(crate) struct Connect {
    /// EDIT indices in the window's [`Chrome`]: endpoint URL, key, model.
    pub e_base: usize,
    pub e_key: usize,
    pub e_model: usize,
    /// Showing the provider list (else one provider's detail).
    pub picking: bool,
    /// The user chose a provider in this window (it is highlighted in the list from then on).
    chosen: bool,
    pub provider: usize,
    /// What was saved when the window opened.
    loaded: Settings,
    saved_provider: usize,
    api_style: String,
    first: usize,
    found: Vec<String>,
    pub note: Option<(String, Tone)>,
    probe: u32,
    probed: u64,
    drop: Option<DropList>,
    revealed: bool,
    /// The model field was filled by Foxy (a default), not chosen by the user: a better default may replace it.
    model_auto: bool,
    wait: Option<Wait>,
    /// Local servers that answered (None = not checked yet).
    local: Option<Vec<String>>,
}

impl Connect {
    pub fn new(e_base: usize, e_key: usize, e_model: usize) -> Connect {
        Connect {
            e_base,
            e_key,
            e_model,
            picking: true,
            chosen: false,
            provider: 0,
            loaded: Settings::default(),
            saved_provider: 0,
            api_style: String::new(),
            first: 0,
            found: Vec::new(),
            note: None,
            probe: 0,
            probed: 0,
            drop: None,
            revealed: false,
            model_auto: false,
            wait: None,
            local: None,
        }
    }

    pub fn p(&self) -> &'static Provider {
        &PROVIDERS[self.provider]
    }

    fn text(&self, c: &Chrome, i: usize) -> String {
        edit_text(c.edits[i]).trim().to_string()
    }

    /// Start from the saved settings: the saved provider's detail when a key exists, else the list.
    pub fn load(&mut self, c: &Chrome, s: &Settings) {
        self.stop_wait(c);
        self.provider = providers::detect(&s.base_url);
        self.saved_provider = self.provider;
        self.api_style = s.api_style.clone();
        self.picking = !s.has_key;
        self.chosen = false;
        self.first = 0;
        set_text(c.edits[self.e_base], &s.base_url);
        set_text(c.edits[self.e_model], &s.model);
        set_text(c.edits[self.e_key], "");
        self.cues(c, s);
        self.revealed = false;
        reveal(c.edits[self.e_key], false);
        self.found.clear();
        self.note = None;
        self.drop = None;
        self.probed = 0;
        self.model_auto = false;
        self.loaded = s.clone();
        ui::emit(FaceEvent::FindLocal);
    }

    fn has_saved_key(&self) -> bool {
        self.loaded.keys.iter().any(|k| k == self.p().id)
    }

    /// The grey hints in the empty fields.
    fn cues(&self, c: &Chrome, s: &Settings) {
        set_cue(c.edits[self.e_base], "https://…/v1");
        set_cue(c.edits[self.e_model], t(Msg::ModelCue));
        self.cue_key(c, s);
    }

    /// The interface language changed: the field hints follow (the rest is laid out again by the window).
    pub fn relanguage(&self, c: &Chrome) {
        self.cues(c, &self.loaded);
    }

    fn cue_key(&self, c: &Chrome, s: &Settings) {
        let p = self.p();
        let saved = s.keys.iter().any(|k| k == p.id);
        let cue = if saved {
            t(Msg::KeyCueSaved).to_string()
        } else if p.is_custom() {
            t(Msg::KeyCueOptional).to_string()
        } else if p.key_hint.is_empty() {
            t(Msg::KeyCue).to_string()
        } else {
            tf(Msg::KeyCueHint, &[("hint", &p.key_hint_text())])
        };
        set_cue(c.edits[self.e_key], &cue);
    }

    /// Everything needed to talk to the provider is there (a key, or none is needed).
    pub fn ready(&self, c: &Chrome) -> bool {
        match self.p().auth {
            Auth::Local => true,
            Auth::Custom => {
                let u = self.text(c, self.e_base);
                u.starts_with("https://") || u.starts_with("http://")
            }
            Auth::Key | Auth::Browser => self.has_saved_key() || !self.text(c, self.e_key).is_empty(),
        }
    }

    /// Something differs from what was saved (a new key, provider or model).
    pub fn dirty(&self, c: &Chrome) -> bool {
        !self.text(c, self.e_key).is_empty()
            || self.provider != self.saved_provider
            || self.text(c, self.e_model) != self.loaded.model.trim()
            || self.text(c, self.e_base).trim_end_matches('/') != self.loaded.base_url.trim_end_matches('/')
            || self.api_style != self.loaded.api_style
    }

    /// Why the window can't save yet, if it can't.
    pub fn problem(&self, c: &Chrome) -> Option<String> {
        if self.picking && self.provider == self.saved_provider {
            return None;
        }
        let p = self.p();
        if p.is_custom() {
            let u = self.text(c, self.e_base);
            return (!(u.starts_with("https://") || u.starts_with("http://"))).then(|| t(Msg::NeedHttps).into());
        }
        (!self.ready(c)).then(|| match p.auth {
            Auth::Browser => tf(Msg::NeedSignIn, &[("name", &p.display_name())]),
            _ => tf(Msg::NeedKey, &[("name", &p.display_name())]),
        })
    }

    /// The edit to focus to fix [`Connect::problem`].
    pub fn problem_edit(&self) -> usize {
        if self.p().is_custom() { self.e_base } else { self.e_key }
    }

    /// `s` with this provider's endpoint, model, key (typed, fetched, or the local placeholder) and API style.
    pub fn fill(&self, c: &Chrome, s: Settings) -> Settings {
        if self.picking && self.provider == self.saved_provider {
            return s;
        }
        let p = self.p();
        let typed = self.text(c, self.e_key);
        let new_key = if !typed.is_empty() {
            Some(typed)
        } else if p.auth == Auth::Local || (p.is_custom() && !self.has_saved_key()) {
            Some(p.local_key.to_string())
        } else {
            None
        };
        Settings {
            base_url: self.text(c, self.e_base).trim_end_matches('/').to_string(),
            model: self.text(c, self.e_model),
            new_key,
            api_style: self.api_style.clone(),
            ..s
        }
    }

    /// Choose provider `i`: its detail, its endpoint and default model (or the saved ones when it is the saved
    /// provider), then list its models when that's possible. Returns the EDIT to focus.
    pub fn pick(&mut self, c: &Chrome, i: usize) -> Option<usize> {
        self.stop_wait(c);
        let was_custom = self.p().is_custom();
        self.provider = i;
        self.picking = false;
        self.chosen = true;
        self.drop = None;
        self.found.clear();
        self.note = None;
        self.probed = 0;
        let p = self.p();
        let loaded = self.loaded.clone();
        if i == self.saved_provider {
            set_text(c.edits[self.e_base], &loaded.base_url);
            set_text(c.edits[self.e_model], &loaded.model);
            self.api_style = loaded.api_style.clone();
            self.model_auto = false;
        } else {
            if !(p.is_custom() && was_custom) {
                set_text(c.edits[self.e_base], p.base);
            }
            set_text(c.edits[self.e_model], p.default_model());
            self.api_style = String::new();
            self.model_auto = true;
        }
        set_text(c.edits[self.e_key], "");
        self.cue_key(c, &loaded);
        if self.ready(c) && !p.is_custom() {
            self.start_probe(c);
        }
        match p.auth {
            Auth::Custom => Some(self.e_base),
            Auth::Key if !self.has_saved_key() => Some(self.e_key),
            _ => None,
        }
    }

    /// Ask the app to list the models with what is typed now.
    pub fn start_probe(&mut self, c: &Chrome) {
        if !self.ready(c) {
            self.note = Some((t(Msg::NeedKeyForModels).into(), Tone::Muted));
            return;
        }
        let s = self.fill(c, self.loaded.clone());
        self.probe = next_probe();
        self.probed = signature(&s);
        self.note = Some((t(Msg::Checking).into(), Tone::Muted));
        ui::emit(FaceEvent::ProbeModels { id: self.probe, settings: s });
    }

    /// Probe again only if the endpoint or key changed since the last probe.
    pub fn probe_if_changed(&mut self, c: &Chrome) {
        if self.picking {
            return;
        }
        let s = self.fill(c, self.loaded.clone());
        if signature(&s) != self.probed && self.ready(c) {
            self.start_probe(c);
        }
    }

    /// The app's answer to a probe. Returns true when it was this window's.
    pub fn models(&mut self, c: &Chrome, list: &ModelList) -> bool {
        if list.id != self.probe {
            return false;
        }
        let p = self.p();
        self.found = providers::rank(p, list.models.as_deref().unwrap_or(&[]));
        self.note = Some(models_note(list));
        let current = self.text(c, self.e_model);
        let listed = self.found.iter().any(|m| providers::same_model(m, &current));
        if !self.found.is_empty()
            && (current.is_empty() || (self.model_auto && !listed))
            && let Some(best) = providers::pick_default(p, &self.found)
        {
            set_text(c.edits[self.e_model], &best);
            self.model_auto = true;
        }
        true
    }

    /// Local servers found by the app.
    pub fn local(&mut self, found: &[String]) {
        self.local = Some(found.to_vec());
    }

    // --- Waiting for the browser or the clipboard -------------------------------------------------------------

    fn start_wait(&mut self, c: &Chrome, what: Waiting, for_: Duration) {
        self.stop_wait(c);
        if what == Waiting::Clipboard {
            win::listen_clipboard(c.hwnd, true);
        }
        // SAFETY: a timer on our own window, killed in `stop_wait`.
        unsafe { SetTimer(Some(c.hwnd), TIMER, 1000, None) };
        // The browser has to come in front of this (normally topmost) window.
        win::set_topmost(c.hwnd, false);
        self.wait = Some(Wait { what, until: Instant::now() + for_ });
    }

    /// Stop waiting (Cancel, a key arrived, the window closed).
    pub fn stop_wait(&mut self, c: &Chrome) {
        let Some(w) = self.wait.take() else { return };
        win::set_topmost(c.hwnd, true);
        match w.what {
            Waiting::Clipboard => win::listen_clipboard(c.hwnd, false),
            Waiting::Browser(id) => ui::emit(FaceEvent::CancelSignIn(id)),
        }
        // SAFETY: our own timer.
        unsafe {
            let _ = KillTimer(Some(c.hwnd), TIMER);
        }
    }

    pub fn waiting(&self) -> bool {
        self.wait.is_some()
    }

    fn sign_in(&mut self, c: &Chrome) {
        let id = next_probe();
        self.start_wait(c, Waiting::Browser(id), BROWSER_WAIT);
        self.note = None;
        ui::emit(FaceEvent::SignIn { id, provider: self.p().id.to_string() });
    }

    /// The browser sign-in finished. Returns true when it was this window's and a key arrived (bring the window
    /// back to the front).
    pub fn signed_in(&mut self, c: &Chrome, id: u32, result: &Result<Secret, String>) -> bool {
        if !matches!(self.wait, Some(Wait { what: Waiting::Browser(w), .. }) if w == id) {
            return false;
        }
        // The app already stopped listening; don't ask it to cancel.
        self.wait = None;
        win::set_topmost(c.hwnd, true);
        // SAFETY: our own timer.
        unsafe {
            let _ = KillTimer(Some(c.hwnd), TIMER);
        }
        match result {
            Ok(key) => {
                set_text(c.edits[self.e_key], &key.0);
                self.start_probe(c);
                let note = tf(Msg::SignedIn, &[("name", &self.p().display_name()), ("key", &providers::mask(&key.0))]);
                self.note = Some((note, Tone::Ok));
                true
            }
            Err(e) => {
                self.note = Some((e.clone(), Tone::Bad));
                false
            }
        }
    }

    fn get_key(&mut self, c: &Chrome) {
        let p = self.p();
        if win::open_url(p.page) {
            self.start_wait(c, Waiting::Clipboard, CLIPBOARD_WAIT);
            self.note = None;
        } else {
            self.note = Some((tf(Msg::CantOpenBrowserAt, &[("url", &p.page)]), Tone::Bad));
        }
    }

    /// WM_CLIPBOARDUPDATE: while waiting for a key, take the clipboard if it holds one of this provider's keys.
    /// Anything else is ignored and not kept. Returns true when a key was filled in.
    pub fn clipboard(&mut self, c: &Chrome) -> bool {
        if !matches!(self.wait, Some(Wait { what: Waiting::Clipboard, .. })) {
            return false;
        }
        let Some(shape) = self.p().key else { return false };
        let Some(text) = win::clipboard_text(c.hwnd) else { return false };
        if !shape.matches(&text) {
            return false;
        }
        let key = text.trim().to_string();
        self.stop_wait(c);
        set_text(c.edits[self.e_key], &key);
        self.start_probe(c);
        self.note = Some((tf(Msg::KeyFromClipboard, &[("key", &providers::mask(&key))]), Tone::Ok));
        true
    }

    /// WM_TIMER: count down; give up when the time is over. Returns true when something changed on screen.
    pub fn tick(&mut self, c: &Chrome) -> bool {
        let Some(w) = &self.wait else { return false };
        if Instant::now() < w.until {
            return true;
        }
        let what = w.what;
        self.stop_wait(c);
        self.note = Some(match what {
            Waiting::Clipboard => (t(Msg::ClipboardStopped).into(), Tone::Muted),
            Waiting::Browser(_) => (t(Msg::BrowserNoAnswer).into(), Tone::Bad),
        });
        true
    }

    // --- The model list -----------------------------------------------------------------------------------

    pub fn dropping(&self) -> bool {
        self.drop.is_some()
    }

    fn rows(&self) -> Vec<String> {
        self.drop.as_ref().map(|d| filter_models(&self.found, &d.filter)).unwrap_or_default()
    }

    pub fn open_drop(&mut self, c: &Chrome, filter: String) {
        let current = self.text(c, self.e_model);
        let rows = filter_models(&self.found, &filter);
        let sel = rows.iter().position(|m| *m == current).or((!filter.is_empty() && !rows.is_empty()).then_some(0));
        self.drop = Some(DropList { filter, sel, first: 0 });
    }

    pub fn close_drop(&mut self) -> bool {
        self.drop.take().is_some()
    }

    pub fn pick_row(&mut self, c: &Chrome, i: usize) {
        if let (Some(m), true) = (self.rows().get(i), self.drop.is_some()) {
            let e = c.edits[self.e_model];
            set_text(e, m);
            self.model_auto = false;
            // SAFETY: caret to the end of our own EDIT.
            unsafe { SendMessageW(e, EM_SETSEL, Some(WPARAM(m.len())), Some(LPARAM(m.len() as isize))) };
        }
        self.drop = None;
    }

    fn visible_rows(&self, c: &Chrome, items: &[Item<impl Copy>]) -> usize {
        items
            .iter()
            .find_map(|it| match it {
                Item::List { r, row_h, .. } => Some(((r.bottom - r.top - c.px(8.0)) / (*row_h).max(1)) as usize),
                _ => None,
            })
            .unwrap_or(1)
            .max(1)
    }

    pub fn keep_sel_visible(&mut self, c: &Chrome, items: &[Item<impl Copy>]) {
        let vis = self.visible_rows(c, items);
        if let Some(d) = self.drop.as_mut()
            && let Some(s) = d.sel
        {
            if s < d.first {
                d.first = s;
            } else if s >= d.first + vis {
                d.first = s + 1 - vis;
            }
        }
    }

    fn move_sel(&mut self, delta: i32) {
        let n = self.rows().len();
        if let Some(d) = self.drop.as_mut()
            && n > 0
        {
            let cur = d.sel.map_or(if delta > 0 { -1 } else { n as i32 }, |s| s as i32);
            d.sel = Some((cur + delta).clamp(0, n as i32 - 1) as usize);
        }
    }

    /// The mouse wheel: scroll the open model list, else the provider list.
    pub fn wheel(&mut self, c: &Chrome, items: &[Item<impl Copy>], rows: i32) {
        if self.drop.is_some() {
            let (n, vis) = (self.rows().len(), self.visible_rows(c, items));
            if let Some(d) = self.drop.as_mut() {
                d.first = (d.first as i32 + rows).clamp(0, n.saturating_sub(vis) as i32) as usize;
            }
        } else if self.picking {
            let all = entries().len();
            let more_below = items.iter().any(|it| matches!(it, Item::Thumb { .. }))
                && !items.iter().any(|it| matches!(it, Item::Row { last: true, .. }));
            if rows < 0 || more_below {
                self.first = (self.first as i32 + rows.signum()).clamp(0, all as i32 - 1) as usize;
            }
        }
    }

    /// Keys from an EDIT: Enter/Esc for the open list, Up/Down in the model field. Some(_) when handled.
    pub fn form_key(&mut self, c: &Chrome, items: &[Item<impl Copy>], vk: u16, edit: Option<usize>) -> Option<()> {
        if vk == VK_RETURN.0 && self.drop.is_some() {
            match self.drop.as_ref().and_then(|d| d.sel) {
                Some(s) => self.pick_row(c, s),
                None => self.drop = None,
            }
            return Some(());
        }
        if vk == VK_ESCAPE.0 && self.drop.is_some() {
            self.drop = None;
            return Some(());
        }
        if edit == Some(self.e_model) && (vk == VK_DOWN.0 || vk == VK_UP.0) {
            if self.drop.is_none() {
                self.open_drop(c, String::new());
            } else {
                self.move_sel(if vk == VK_DOWN.0 { 1 } else { -1 });
            }
            self.keep_sel_visible(c, items);
            return Some(());
        }
        None
    }

    /// EN_CHANGE from one of this area's EDITs (typed by the user).
    pub fn changed(&mut self, c: &Chrome, i: usize) {
        if i == self.e_model {
            self.model_auto = false;
            if !self.found.is_empty() {
                let filter = self.text(c, i);
                let any = !filter_models(&self.found, &filter).is_empty();
                match self.drop.as_mut() {
                    Some(d) => {
                        d.filter = filter;
                        d.first = 0;
                        d.sel = any.then_some(0);
                    }
                    None => self.open_drop(c, filter),
                }
            }
        } else if i == self.e_key {
            let key = self.text(c, i);
            if matches!(self.wait, Some(Wait { what: Waiting::Clipboard, .. })) && !key.is_empty() {
                self.stop_wait(c);
            }
            // A pasted key that looks right is checked at once.
            if self.p().key.is_some_and(|k| k.matches(&key)) {
                self.start_probe(c);
            }
        }
    }

    /// A click on one of this area's spots. Returns the EDIT to focus, if any.
    pub fn click(&mut self, c: &Chrome, hot: CHot) -> Option<usize> {
        match hot {
            CHot::Provider(i) => return self.pick(c, i),
            CHot::Change => {
                self.stop_wait(c);
                self.picking = true;
                self.drop = None;
                // Show the chosen provider in the list.
                let at = entries().iter().position(|e| *e == Entry::Provider(self.provider)).unwrap_or(0);
                self.first = at.saturating_sub(3);
                ui::emit(FaceEvent::FindLocal);
            }
            CHot::SignIn => self.sign_in(c),
            CHot::StopWait => {
                self.stop_wait(c);
                self.note = None;
            }
            CHot::GetKey => self.get_key(c),
            CHot::Reveal => {
                self.revealed = !self.revealed;
                reveal(c.edits[self.e_key], self.revealed);
            }
            CHot::Drop => {
                if self.drop.is_some() {
                    self.drop = None;
                } else {
                    self.open_drop(c, String::new());
                }
                return Some(self.e_model);
            }
            CHot::Row(i) => self.pick_row(c, i),
            CHot::Style(i) => self.api_style = STYLES[i].0.to_string(),
            CHot::Retry => {
                self.start_probe(c);
                ui::emit(FaceEvent::FindLocal);
            }
        }
        None
    }

    // --- Layout -----------------------------------------------------------------------------------------------

    fn status(&self, i: usize) -> Option<(String, Tone, bool)> {
        let p = &PROVIDERS[i];
        if i == self.saved_provider && self.loaded.has_key {
            return Some((t(Msg::InUse).into(), Tone::Ok, true));
        }
        if p.auth == Auth::Local {
            return self.local.as_ref().map(|l| {
                if l.iter().any(|x| x == p.id) { (t(Msg::Running).into(), Tone::Ok, true) } else { (t(Msg::NotRunning).into(), Tone::Muted, false) }
            });
        }
        self.loaded.keys.iter().any(|k| k == p.id).then(|| (t(Msg::KeySaved).into(), Tone::Muted, false))
    }

    fn badge<H>(&self, c: &Chrome, items: &mut Vec<Item<H>>, i: usize, x: i32, cy: i32, size: f64) {
        let s = c.px(size);
        let p = &PROVIDERS[i];
        items.push(Item::Badge { r: rect(x, cy - s / 2, x + s, cy + s / 2), mark: p.mark, color: p.color, logo: p.id });
    }

    /// The provider list between `top` and `bottom`.
    fn layout_list<H: Copy>(&self, c: &Chrome, items: &mut Vec<Item<H>>, (x0, x1, top, bottom): (i32, i32, i32, i32), map: &impl Fn(CHot) -> H) {
        let t = c.theme;
        let p = |d: f64| c.px(d);
        let all = entries();
        let first = self.first.min(all.len().saturating_sub(1));
        let (row_h, head_h) = (p(48.0), p(30.0));
        let mut y = top;
        let mut shown = 0;
        let right = x1 - p(12.0);
        for (k, e) in all.iter().enumerate().skip(first) {
            let h = if matches!(e, Entry::Header(_)) { head_h } else { row_h };
            if y + h > bottom {
                break;
            }
            match *e {
                Entry::Header(g) => {
                    items.push(Item::Text { r: rect(x0 + p(4.0), y + p(8.0), x1, y + h), s: g.title().to_uppercase(), font: F::Small, color: t.muted, align: DT_LEFT });
                }
                Entry::Provider(i) => {
                    let pr = &PROVIDERS[i];
                    let r = rect(x0, y + p(2.0), right, y + h - p(2.0));
                    items.push(Item::Row { r, on: i == self.provider && (self.chosen || self.loaded.has_key), last: k + 1 == all.len(), hot: map(CHot::Provider(i)) });
                    let cy = (r.top + r.bottom) / 2;
                    self.badge(c, items, i, r.left + p(10.0), cy, 30.0);
                    let tx = r.left + p(52.0);
                    let status = self.status(i);
                    let sw = status.as_ref().map_or(0, |(s, ..)| c.text_w(F::Small, s) + p(12.0));
                    items.push(Item::Text { r: rect(tx, r.top + p(5.0), r.right - sw - p(8.0), cy + p(1.0)), s: pr.display_name().into(), font: F::Semi, color: t.text, align: DT_LEFT });
                    items.push(Item::Text { r: rect(tx, cy + p(1.0), r.right - sw - p(8.0), r.bottom - p(5.0)), s: pr.hint().into(), font: F::Small, color: t.muted, align: DT_LEFT });
                    if let Some((s, tone, accent)) = status {
                        let color = if accent { ACCENT_TEXT } else { tone.color(&t) };
                        items.push(Item::Text { r: rect(r.right - sw - p(4.0), r.top, r.right - p(12.0), r.bottom), s, font: F::Small, color, align: DT_RIGHT });
                    }
                }
            }
            y += h;
            shown += 1;
        }
        // A scroll bar when the list doesn't fit.
        if first > 0 || first + shown < all.len() {
            let track = (bottom - top) as f32;
            let th = (track * shown as f32 / all.len() as f32).max(p(24.0) as f32);
            let span = (all.len() - shown).max(1) as f32;
            let ty = top as f32 + (track - th) * (first as f32 / span).min(1.0);
            items.push(Item::Thumb { r: rect(x1 - p(4.0), ty as i32, x1 - p(1.0), (ty + th) as i32) });
        }
    }

    /// The connect area from `top` (at most down to `bottom`). Returns where it ends.
    pub fn layout<H: Copy>(&self, c: &Chrome, items: &mut Vec<Item<H>>, (x0, x1, top, bottom): (i32, i32, i32, i32), map: impl Fn(CHot) -> H) -> i32 {
        let tr = t;
        if self.picking {
            self.layout_list(c, items, (x0, x1, top, bottom), &map);
            return bottom;
        }
        let t = c.theme;
        let p = |d: f64| c.px(d);
        let pr = self.p();
        let fh = p(38.0);
        let label = |items: &mut Vec<Item<H>>, y: i32, s: &str| {
            items.push(Item::Text { r: rect(x0, y, x1, y + p(20.0)), s: s.into(), font: F::Semi, color: t.secondary, align: DT_LEFT });
        };
        let link_right = |items: &mut Vec<Item<H>>, y: i32, s: &str, hot: CHot| {
            let w = c.text_w(F::Label, s) + p(12.0);
            items.push(Item::Button { r: rect(x1 - w, y - p(4.0), x1 + p(4.0), y + p(22.0)), s: s.into(), style: Btn::Link, enabled: true, hot: map(hot) });
        };
        let left = self.wait.as_ref().map(|w| clock(w.until.saturating_duration_since(Instant::now())));
        // The chosen provider, with a way back to the list.
        let head = rect(x0, top, x1, top + p(54.0));
        items.push(Item::Panel { r: head });
        let cy = (head.top + head.bottom) / 2;
        self.badge(c, items, self.provider, head.left + p(12.0), cy, 32.0);
        let cw = c.text_w(F::Label, i18n::t(Msg::Change)) + p(20.0);
        let tx = head.left + p(56.0);
        items.push(Item::Text { r: rect(tx, head.top + p(7.0), head.right - cw, cy + p(1.0)), s: pr.display_name().into(), font: F::Semi, color: t.text, align: DT_LEFT });
        let sub = tr(match pr.auth {
            Auth::Browser => Msg::SubBrowser,
            Auth::Key => Msg::SubKey,
            Auth::Local => Msg::SubLocal,
            Auth::Custom => Msg::SubCustom,
        });
        items.push(Item::Text { r: rect(tx, cy + p(1.0), head.right - cw, head.bottom - p(7.0)), s: sub.into(), font: F::Small, color: t.muted, align: DT_LEFT });
        items.push(Item::Button { r: rect(head.right - cw - p(6.0), head.top + p(11.0), head.right - p(6.0), head.bottom - p(11.0)), s: tr(Msg::Change).into(), style: Btn::Link, enabled: true, hot: map(CHot::Change) });
        let mut y = head.bottom + p(16.0);

        let key_field = |items: &mut Vec<Item<H>>, y: i32| {
            let word = tr(if self.revealed { Msg::Hide } else { Msg::Show });
            items.push(Item::Field { r: rect(x0, y, x1, y + fh), edit: self.e_key, button: Some((Glyph::Word(word), map(CHot::Reveal))) });
        };
        match pr.auth {
            Auth::Browser => {
                match (&self.wait, &left) {
                    (Some(Wait { what: Waiting::Browser(_), .. }), Some(left)) => {
                        let s = tf(Msg::WaitingBrowser, &[("time", left)]);
                        items.push(Item::Button { r: rect(x0, y, x1, y + fh), s, style: Btn::Secondary, enabled: true, hot: map(CHot::StopWait) });
                    }
                    _ => {
                        let s = tf(Msg::SignInWith, &[("name", &pr.display_name())]);
                        items.push(Item::Button { r: rect(x0, y, x1, y + fh), s, style: Btn::Primary, enabled: true, hot: map(CHot::SignIn) });
                    }
                }
                y += fh + p(8.0);
                let why = tr(Msg::SignInWhy);
                let wh = c.para_h(F::Small, why, x1 - x0);
                items.push(Item::Para { r: rect(x0, y, x1, y + wh), s: why.into(), font: F::Small, color: t.muted });
                y += wh.max(p(34.0)) + p(14.0);
                label(items, y, tr(Msg::OrPasteKey));
                link_right(items, y, tr(Msg::GetKey), CHot::GetKey);
                key_field(items, y + p(22.0));
                y += p(22.0) + fh + p(8.0);
                y = self.wait_line(c, items, y, (x0, x1), &left, &map);
            }
            Auth::Key => {
                label(items, y, tr(Msg::ApiKey));
                link_right(items, y, tr(Msg::GetKey), CHot::GetKey);
                key_field(items, y + p(22.0));
                y += p(22.0) + fh + p(8.0);
                y = self.wait_line(c, items, y, (x0, x1), &left, &map);
            }
            Auth::Local => {
                let running = self.local.as_ref().map(|l| l.iter().any(|x| x == pr.id));
                let (s, tone) = match (&self.note, running) {
                    (Some((n, Tone::Bad)), _) => (n.clone(), Tone::Bad),
                    (_, Some(true)) => (tf(Msg::LocalRunning, &[("name", &pr.name)]), Tone::Ok),
                    (_, Some(false)) => (tf(Msg::LocalNotRunning, &[("name", &pr.name)]), Tone::Bad),
                    (_, None) => (tr(Msg::LocalLooking).into(), Tone::Muted),
                };
                let color = if tone == Tone::Ok { ACCENT_TEXT } else { tone.color(&t) };
                items.push(Item::Para { r: rect(x0, y, x1, y + p(36.0)), s, font: F::Label, color });
                y += p(40.0);
                let rw = c.text_w(F::Semi, tr(Msg::Retry)) + p(32.0);
                items.push(Item::Button { r: rect(x0, y, x0 + rw, y + p(32.0)), s: tr(Msg::Retry).into(), style: Btn::Secondary, enabled: true, hot: map(CHot::Retry) });
                let get = tf(Msg::GetApp, &[("name", &pr.name)]);
                let gw = c.text_w(F::Label, &get) + p(16.0);
                items.push(Item::Button { r: rect(x0 + rw + p(8.0), y, x0 + rw + p(8.0) + gw, y + p(32.0)), s: get, style: Btn::Link, enabled: true, hot: map(CHot::GetKey) });
                y += p(44.0);
            }
            Auth::Custom => {
                label(items, y, tr(Msg::EndpointUrl));
                items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: self.e_base, button: None });
                y += p(22.0) + fh + p(12.0);
                label(items, y, tr(Msg::ApiKey));
                key_field(items, y + p(22.0));
                y += p(22.0) + fh + p(12.0);
                label(items, y, tr(Msg::ApiStyle));
                let names: Vec<&str> = STYLES.iter().map(|s| if s.0.is_empty() { tr(Msg::StyleAuto) } else { s.1 }).collect();
                let on = STYLES.iter().position(|s| s.0.eq_ignore_ascii_case(self.api_style.trim())).unwrap_or(0);
                items.extend(c.chips(x0, y + p(22.0), &names, on, |i| map(CHot::Style(i))));
                y += p(22.0) + p(32.0) + p(12.0);
            }
        }
        // The model, from the endpoint's own list, with the name people know it by.
        label(items, y, tr(Msg::Model));
        let id = self.text(c, self.e_model);
        let name = providers::friendly(&id);
        if name != id {
            let lw = c.text_w(F::Semi, tr(Msg::Model)) + p(16.0);
            items.push(Item::Text { r: rect(x0 + lw, y, x1, y + p(20.0)), s: name, font: F::Small, color: t.muted, align: DT_RIGHT });
        }
        items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: self.e_model, button: Some((Glyph::Chevron, map(CHot::Drop))) });
        y += p(22.0) + fh + p(6.0);
        if (pr.auth != Auth::Local || matches!(self.note, Some((_, Tone::Ok))))
            && let Some((s, tone)) = &self.note
        {
            let color = if *tone == Tone::Ok { ACCENT_TEXT } else { tone.color(&t) };
            items.push(Item::Para { r: rect(x0, y, x1, (y + p(34.0)).min(bottom)), s: s.clone(), font: F::Small, color });
        }
        y + p(36.0)
    }

    /// Under the key field: the clipboard countdown, or what keys look like.
    fn wait_line<H: Copy>(&self, c: &Chrome, items: &mut Vec<Item<H>>, y: i32, (x0, x1): (i32, i32), left: &Option<String>, map: &impl Fn(CHot) -> H) -> i32 {
        let t = c.theme;
        let p = |d: f64| c.px(d);
        let pr = self.p();
        if let (Some(Wait { what: Waiting::Clipboard, .. }), Some(left)) = (&self.wait, left) {
            let s = tf(Msg::CopyKeyNow, &[("time", left)]);
            let sw = c.text_w(F::Label, i18n::t(Msg::Stop)) + p(12.0);
            items.push(Item::Text { r: rect(x0, y, x1 - sw - p(4.0), y + p(20.0)), s, font: F::Small, color: ACCENT_TEXT, align: DT_LEFT });
            items.push(Item::Button { r: rect(x1 - sw, y - p(3.0), x1 + p(4.0), y + p(23.0)), s: i18n::t(Msg::Stop).into(), style: Btn::Link, enabled: true, hot: map(CHot::StopWait) });
        } else {
            let s = if self.has_saved_key() {
                i18n::t(Msg::KeyIsSaved).to_string()
            } else {
                tf(Msg::KeyStays, &[("hint", &pr.key_hint_text())])
            };
            items.push(Item::Text { r: rect(x0, y, x1, y + p(20.0)), s, font: F::Small, color: t.muted, align: DT_LEFT });
        }
        y + p(30.0)
    }

    /// The open model list under (or above) the model field, kept between `top` and `bottom`.
    pub fn list_item<H: Copy>(&self, c: &Chrome, items: &[Item<H>], top: i32, bottom: i32, hot: fn(usize) -> H) -> Option<Item<H>> {
        let d = self.drop.as_ref()?;
        let field = items.iter().find_map(|it| match it {
            Item::Field { r, edit, .. } if *edit == self.e_model => Some(*r),
            _ => None,
        })?;
        let p = |x: f64| c.px(x);
        let ids = self.rows();
        let best = providers::pick_default(self.p(), &self.found);
        let rows: Vec<String> = ids.iter().map(|m| model_row(m, best.as_deref() == Some(m.as_str()) && !self.p().models.is_empty())).collect();
        let row_h = p(30.0);
        let want = (rows.len().max(2) as i32) * row_h + p(8.0);
        let below = bottom - (field.bottom + p(4.0));
        let above = field.top - p(4.0) - top;
        let r = if want <= below || below >= above {
            rect(field.left, field.bottom + p(4.0), field.right, field.bottom + p(4.0) + want.min(below))
        } else {
            rect(field.left, field.top - p(4.0) - want.min(above), field.right, field.top - p(4.0))
        };
        let empty = t(if self.found.is_empty() { Msg::NoModelsYet } else { Msg::NoModelMatch });
        Some(Item::List { r, rows, sel: d.sel, first: d.first, row_h, empty: empty.into(), hot })
    }
}

/// A fingerprint of the endpoint, key and style, to probe again only when one changed (never kept as text).
fn signature(s: &Settings) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (&s.base_url, &s.new_key, &s.api_style).hash(&mut h);
    h.finish()
}
