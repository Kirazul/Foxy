//! The first-run welcome window: Foxy says hi and asks the user's name, offers to connect a model (provider,
//! API key, auto-detected model; skippable), then shows how to call him. Same look and form kit as Settings.
//!
//! The name is stored with [`win::state_set`] (`HKCU\Software\Foxy\UserName`, not a secret); the model settings
//! travel to the app in [`FaceEvent::Welcome`], which saves them like the Settings window does.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_LEFT, DT_RIGHT};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SendMessageW, ShowWindow};

use crate::assets::{self, Art, Image};
use crate::settings::{
    ACCENT_TEXT, Btn, CUSTOM, Chrome, Colors, EDIT_ID, F, Glyph, Item, PROVIDERS, Tone, WM_FORM_KEY, caption_hit,
    client_cursor, ctl_color, edit_text, filter_models, focus_edit, is_claude, key_down, kind_label, models_note,
    next_probe, programmatic, provider_of, rect, reveal, set_cue, set_cursor, set_text,
};
use crate::theme;
use crate::win;
use crate::{FaceEvent, ModelList, Settings, hotkey, ui};

const SIZE: (f64, f64) = (420.0, 580.0);
const TITLE_H: f64 = 48.0;
/// Where the name is kept (HKCU\Software\Foxy).
pub const USER_NAME: &str = "UserName";

const E_NAME: usize = 0;
const E_BASE: usize = 1;
const E_KEY: usize = 2;
const E_MODEL: usize = 3;
const PASSWORDS: [bool; 4] = [false, false, true, false];

/// Hero image slot and avatar slot in `images`.
const HERO: usize = 0;
const AVATAR: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hot {
    Close,
    Next,
    Back,
    Skip,
    Provider(usize),
    Reveal,
    Drop,
    Row(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Name,
    Model,
    Tips,
}

struct DropList {
    filter: String,
    sel: Option<usize>,
    first: usize,
}

struct Window {
    c: Chrome,
    visible: bool,
    step: Step,
    s: Settings,
    provider: usize,
    revealed: bool,
    /// "Skip for now" was chosen: no model settings are sent.
    skipped: bool,
    found: Vec<String>,
    note: Option<(String, Tone)>,
    probe: u32,
    probed: String,
    drop: Option<DropList>,
    hover: Option<Hot>,
    pressed: Option<Hot>,
    items: Vec<Item<Hot>>,
    images: Vec<Image>,
    images_dpi: u32,
}

thread_local! {
    static STATE: RefCell<Option<Window>> = const { RefCell::new(None) };
    static COLORS: Cell<Colors> = const { Cell::new((0xFAF9F5, 0x30302E, 0)) };
}

fn with<R>(f: impl FnOnce(&mut Window) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn init() -> anyhow::Result<()> {
    let c = Chrome::new("FoxyFaceWelcome", "Welcome to Foxy", Some(welcome_proc), &PASSWORDS, &COLORS)?;
    STATE.with(|s| {
        *s.borrow_mut() = Some(Window {
            c,
            visible: false,
            step: Step::Name,
            s: Settings::default(),
            provider: 0,
            revealed: false,
            skipped: false,
            found: Vec::new(),
            note: None,
            probe: 0,
            probed: String::new(),
            drop: None,
            hover: None,
            pressed: None,
            items: Vec::new(),
            images: Vec::new(),
            images_dpi: 0,
        })
    });
    Ok(())
}

pub fn destroy() {
    with(|w| w.c.destroy());
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Open the welcome window; `s` are the current settings (the base URL and model start from them).
pub fn show(s: Settings) {
    let open = with(|w| {
        if !w.visible {
            w.load(s);
            w.c.apply_theme(theme::current());
            w.c.show_centered(SIZE);
            w.visible = true;
            w.relayout();
        }
        (w.c.hwnd, w.c.edits[E_NAME])
    });
    if let Some((hwnd, name)) = open {
        win::force_foreground(hwnd, Some(name));
    }
}

/// Models found (answer to this window's probe).
pub fn models(list: &ModelList) {
    with(|w| {
        if !w.visible || list.id != w.probe {
            return;
        }
        w.found = list.models.clone().unwrap_or_default();
        w.note = Some(models_note(list));
        w.relayout();
    });
}

fn hide() {
    with(|w| {
        w.visible = false;
        w.drop = None;
        set_text(w.c.edits[E_KEY], "");
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(w.c.hwnd, SW_HIDE);
        }
    });
}

/// Store the name, tell the app, close.
fn finish() {
    let done = with(|w| {
        let name = w.text(E_NAME);
        let key = w.text(E_KEY);
        // Only a newly typed key changes the model setup; an existing setup is never touched from here
        // (Settings is the place to change it).
        let settings = (!w.skipped && !key.is_empty()).then(|| w.collect());
        (name, settings)
    });
    if let Some((name, settings)) = done {
        if !name.is_empty() {
            win::state_set(USER_NAME, &name);
        }
        ui::emit(FaceEvent::Welcome { name, settings });
        hide();
    }
}

/// What a key or click asks for once the state is released.
enum Action {
    None,
    Finish,
    Hide,
    Focus(HWND),
}

fn act(a: Option<Action>) {
    match a {
        Some(Action::Finish) => finish(),
        Some(Action::Hide) => hide(),
        Some(Action::Focus(e)) => focus_edit(e),
        _ => {}
    }
}

impl Window {
    fn load(&mut self, s: Settings) {
        let e = &self.c.edits;
        set_text(e[E_NAME], "");
        set_cue(e[E_NAME], "Your first name");
        self.provider = if s.has_key { provider_of(&s.base_url) } else { 0 };
        let p = PROVIDERS[self.provider];
        let (base, model) = if s.has_key || self.provider == CUSTOM { (s.base_url.clone(), s.model.clone()) } else { (p.base.into(), p.model.into()) };
        set_text(e[E_BASE], &base);
        set_cue(e[E_BASE], "https://…/v1");
        set_text(e[E_KEY], "");
        set_cue(e[E_KEY], if s.has_key { "•••••••• saved — type to replace" } else { "Paste your API key" });
        set_text(e[E_MODEL], &model);
        set_cue(e[E_MODEL], "Model id");
        self.revealed = false;
        self.skipped = false;
        reveal(e[E_KEY], false);
        self.step = Step::Name;
        self.found.clear();
        self.note = None;
        self.drop = None;
        self.probed.clear();
        self.s = s;
    }

    fn text(&self, i: usize) -> String {
        edit_text(self.c.edits[i]).trim().to_string()
    }

    fn collect(&self) -> Settings {
        let key = self.text(E_KEY);
        Settings {
            base_url: self.text(E_BASE).trim_end_matches('/').to_string(),
            model: self.text(E_MODEL),
            new_key: (!key.is_empty()).then_some(key),
            ..self.s.clone()
        }
    }

    fn images(&mut self) {
        if self.images_dpi == self.c.dpi && !self.images.is_empty() {
            return;
        }
        self.images_dpi = self.c.dpi;
        let hero = assets::source(assets::pose_file(Art::Bottom, foxy_core::Pose::Happy))
            .map(|src| assets::fit_square(&src, self.c.px(128.0)))
            .unwrap_or(Image { w: 1, h: 1, px: vec![0] });
        let avatar = assets::avatar(self.c.px(40.0)).unwrap_or(Image { w: 1, h: 1, px: vec![0] });
        self.images = vec![hero, avatar];
    }

    fn can_continue(&self) -> bool {
        match self.step {
            Step::Name => !self.text(E_NAME).is_empty(),
            Step::Model => self.s.has_key || !self.text(E_KEY).is_empty(),
            Step::Tips => true,
        }
    }

    fn start_probe(&mut self) {
        let s = self.collect();
        if s.new_key.is_none() || !s.base_url.starts_with("http") {
            return;
        }
        self.probed = format!("{}\u{1}{}", s.base_url, signature_of(s.new_key.as_deref().unwrap_or("")));
        self.probe = next_probe();
        self.note = Some(("Checking…".into(), Tone::Muted));
        ui::emit(FaceEvent::ProbeModels { id: self.probe, settings: s });
        self.relayout();
    }

    fn probe_if_changed(&mut self) {
        let s = self.collect();
        let sig = format!("{}\u{1}{}", s.base_url, signature_of(s.new_key.as_deref().unwrap_or("")));
        if sig != self.probed {
            self.start_probe();
        }
    }

    fn pick_provider(&mut self, i: usize) {
        self.provider = i;
        let p = PROVIDERS[i];
        if i != CUSTOM {
            set_text(self.c.edits[E_BASE], p.base);
            set_text(self.c.edits[E_MODEL], p.model);
            self.found.clear();
            self.note = None;
            self.probe_if_changed();
        }
        self.relayout();
    }

    fn rows(&self) -> Vec<String> {
        self.drop.as_ref().map(|d| filter_models(&self.found, &d.filter)).unwrap_or_default()
    }

    fn open_drop(&mut self, filter: String) {
        let current = self.text(E_MODEL);
        let rows = filter_models(&self.found, &filter);
        let sel = rows.iter().position(|m| *m == current).or((!filter.is_empty() && !rows.is_empty()).then_some(0));
        self.drop = Some(DropList { filter, sel, first: 0 });
        self.relayout();
        self.keep_sel_visible();
    }

    fn close_drop(&mut self) {
        if self.drop.take().is_some() {
            self.relayout();
        }
    }

    fn pick_row(&mut self, i: usize) {
        if let Some(m) = self.rows().get(i) {
            let e = self.c.edits[E_MODEL];
            set_text(e, m);
            // SAFETY: caret to the end of our own EDIT.
            unsafe { SendMessageW(e, EM_SETSEL, Some(WPARAM(m.len())), Some(LPARAM(m.len() as isize))) };
        }
        self.close_drop();
    }

    fn visible_rows(&self) -> usize {
        self.items
            .iter()
            .find_map(|it| match it {
                Item::List { r, row_h, .. } => Some(((r.bottom - r.top - self.c.px(8.0)) / (*row_h).max(1)) as usize),
                _ => None,
            })
            .unwrap_or(1)
            .max(1)
    }

    fn keep_sel_visible(&mut self) {
        let vis = self.visible_rows();
        if let Some(d) = self.drop.as_mut()
            && let Some(s) = d.sel
        {
            if s < d.first {
                d.first = s;
            } else if s >= d.first + vis {
                d.first = s + 1 - vis;
            }
        }
        self.relayout();
    }

    fn move_sel(&mut self, delta: i32) {
        let n = self.rows().len();
        if let Some(d) = self.drop.as_mut()
            && n > 0
        {
            let cur = d.sel.map_or(if delta > 0 { -1 } else { n as i32 }, |s| s as i32);
            d.sel = Some((cur + delta).clamp(0, n as i32 - 1) as usize);
        }
        self.keep_sel_visible();
    }

    fn scroll_drop(&mut self, rows: i32) {
        let (n, vis) = (self.rows().len(), self.visible_rows());
        if let Some(d) = self.drop.as_mut() {
            d.first = (d.first as i32 + rows).clamp(0, n.saturating_sub(vis) as i32) as usize;
        }
        self.relayout();
    }

    fn go(&mut self, step: Step) -> Option<Action> {
        if step == Step::Model {
            self.skipped = false;
        }
        self.step = step;
        self.drop = None;
        self.relayout();
        match step {
            Step::Name => Some(Action::Focus(self.c.edits[E_NAME])),
            Step::Model => Some(Action::Focus(self.c.edits[E_KEY])),
            Step::Tips => {
                // SAFETY: keys (Enter = Done) go to our own window on the last step.
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.c.hwnd));
                }
                Some(Action::None)
            }
        }
    }

    fn next(&mut self) -> Option<Action> {
        if !self.can_continue() {
            return Some(Action::None);
        }
        match self.step {
            Step::Name => self.go(Step::Model),
            Step::Model => {
                self.probe_if_changed();
                self.go(Step::Tips)
            }
            Step::Tips => Some(Action::Finish),
        }
    }

    fn click(&mut self, hot: Hot) -> Option<Action> {
        match hot {
            Hot::Close => Some(if self.step == Step::Tips { Action::Finish } else { Action::Hide }),
            Hot::Next => self.next(),
            Hot::Back => self.go(if self.step == Step::Tips { Step::Model } else { Step::Name }),
            Hot::Skip => {
                set_text(self.c.edits[E_KEY], "");
                let a = self.go(Step::Tips);
                self.skipped = true;
                self.relayout();
                a
            }
            Hot::Provider(i) => {
                self.pick_provider(i);
                (i == CUSTOM).then(|| Action::Focus(self.c.edits[E_BASE]))
            }
            Hot::Reveal => {
                self.revealed = !self.revealed;
                reveal(self.c.edits[E_KEY], self.revealed);
                self.relayout();
                None
            }
            Hot::Drop => {
                if self.drop.is_some() {
                    self.close_drop();
                } else {
                    self.open_drop(String::new());
                }
                Some(Action::Focus(self.c.edits[E_MODEL]))
            }
            Hot::Row(i) => {
                self.pick_row(i);
                None
            }
        }
    }

    fn form_key(&mut self, vk: u16, edit: Option<usize>) -> Option<Action> {
        if vk == VK_RETURN.0 {
            if let Some(d) = self.drop.as_ref() {
                match d.sel {
                    Some(s) => self.pick_row(s),
                    None => self.close_drop(),
                }
                return Some(Action::None);
            }
            return self.next();
        }
        if vk == VK_ESCAPE.0 {
            if self.drop.is_some() {
                self.close_drop();
                return Some(Action::None);
            }
            return self.click(Hot::Close);
        }
        if vk == VK_TAB.0 {
            self.close_drop();
            if edit.is_some_and(|e| e == E_BASE || e == E_KEY) {
                self.probe_if_changed();
            }
            return Some(self.c.next_edit(edit, key_down(VK_SHIFT)).map_or(Action::None, |n| Action::Focus(self.c.edits[n])));
        }
        if edit == Some(E_MODEL) && (vk == VK_DOWN.0 || vk == VK_UP.0) {
            if self.drop.is_none() {
                self.open_drop(String::new());
            } else {
                self.move_sel(if vk == VK_DOWN.0 { 1 } else { -1 });
            }
            return Some(Action::None);
        }
        None
    }

    fn changed(&mut self, i: usize) {
        match i {
            E_MODEL if !self.found.is_empty() => {
                let filter = self.text(E_MODEL);
                let any = !filter_models(&self.found, &filter).is_empty();
                match self.drop.as_mut() {
                    Some(d) => {
                        d.filter = filter;
                        d.first = 0;
                        d.sel = any.then_some(0);
                        self.relayout();
                    }
                    None => self.open_drop(filter),
                }
            }
            E_BASE => {
                self.provider = provider_of(&self.text(E_BASE));
                self.relayout();
            }
            _ => self.relayout(),
        }
    }

    fn relayout(&mut self) {
        self.images();
        self.items = self.layout();
        let dropping = self.drop.is_some();
        self.c.sync_edits(&self.items, |i| dropping && i != E_MODEL);
        self.c.invalidate();
    }

    fn layout(&self) -> Vec<Item<Hot>> {
        let t = self.c.theme;
        let p = |d: f64| self.c.px(d);
        let (w, h) = self.c.client();
        let (x0, x1) = (p(28.0), w - p(28.0));
        let step = match self.step {
            Step::Name => 0,
            Step::Model => 1,
            Step::Tips => 2,
        };
        let mut items = vec![
            Item::Dots { r: rect(0, p(14.0), w, p(38.0)), n: 3, on: step },
            Item::Icon { r: rect(w - p(46.0), p(10.0), w - p(14.0), p(42.0)), glyph: Glyph::Close, hot: Hot::Close },
        ];
        let hero = |items: &mut Vec<Item<Hot>>, y: i32| {
            let img = &self.images[HERO];
            items.push(Item::Image { x: (w - img.w) / 2, y, slot: HERO });
        };
        let (by, bh) = (h - p(60.0), p(38.0));
        let primary = |s: &str| Item::Button {
            r: rect(x1 - self.c.text_w(F::Semi, s) - p(40.0), by, x1, by + bh),
            s: s.into(),
            style: Btn::Primary,
            enabled: self.can_continue(),
            hot: Hot::Next,
        };
        let link = |s: &str, hot: Hot| Item::Button {
            r: rect(x0 - p(8.0), by, x0 + self.c.text_w(F::Label, s) + p(8.0), by + bh),
            s: s.into(),
            style: Btn::Link,
            enabled: true,
            hot,
        };
        match self.step {
            Step::Name => {
                hero(&mut items, p(52.0));
                items.push(Item::Text { r: rect(x0, p(188.0), x1, p(226.0)), s: "Hi, I'm Foxy!".into(), font: F::Hero, color: t.text, align: windows::Win32::Graphics::Gdi::DT_CENTER });
                let intro = "I use your PC like a person: I open apps, click, type and find things for you, and I always ask before anything risky.";
                items.push(Item::Center { r: rect(x0, p(236.0), x1, p(296.0)), s: intro.into(), font: F::Label, color: t.secondary });
                items.push(Item::Text { r: rect(x0, p(314.0), x1, p(334.0)), s: "What should I call you?".into(), font: F::Semi, color: t.text, align: DT_LEFT });
                items.push(Item::Field { r: rect(x0, p(340.0), x1, p(380.0)), edit: E_NAME, button: None });
                items.push(primary("Continue"));
            }
            Step::Model => {
                items.push(Item::Image { x: x0, y: p(54.0), slot: AVATAR });
                let name = self.text(E_NAME);
                let title = if name.is_empty() { "Connect a brain".to_string() } else { format!("Nice to meet you, {name}!") };
                items.push(Item::Text { r: rect(x0 + p(52.0), p(54.0), x1, p(94.0)), s: title, font: F::Title, color: t.text, align: DT_LEFT });
                let why = "I think with an AI model: Claude, GPT, or any OpenAI-compatible one. Pick a provider and paste its API key. It stays on this PC, in your Windows user environment.";
                items.push(Item::Para { r: rect(x0, p(106.0), x1, p(170.0)), s: why.into(), font: F::Label, color: t.secondary });
                let names: Vec<&str> = PROVIDERS.iter().map(|p| p.name).collect();
                items.extend(self.c.chips(x0, p(176.0), &names, self.provider, Hot::Provider));
                let mut y = p(226.0);
                let fh = p(38.0);
                let label = |items: &mut Vec<Item<Hot>>, y: i32, s: &str, right: Option<(String, u32)>| {
                    items.push(Item::Text { r: rect(x0, y, x1, y + p(20.0)), s: s.into(), font: F::Semi, color: t.secondary, align: DT_LEFT });
                    if let Some((r, c)) = right {
                        let lw = self.c.text_w(F::Semi, s) + p(16.0);
                        items.push(Item::Text { r: rect(x0 + lw, y, x1, y + p(20.0)), s: r, font: F::Small, color: c, align: DT_RIGHT });
                    }
                };
                let base = self.text(E_BASE);
                let kind = kind_label(&base);
                let kind = (!kind.is_empty()).then(|| (kind.to_string(), if is_claude(&base) { ACCENT_TEXT } else { t.muted }));
                if self.provider == CUSTOM {
                    label(&mut items, y, "Base URL", kind.clone());
                    items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: E_BASE, button: None });
                    y += p(70.0);
                }
                label(&mut items, y, "API key", if self.provider == CUSTOM { None } else { kind });
                let word = if self.revealed { "Hide" } else { "Show" };
                items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: E_KEY, button: Some((Glyph::Word(word), Hot::Reveal)) });
                y += p(70.0);
                let note = self.note.as_ref().map(|(s, tone)| (s.clone(), tone.color(&t)));
                label(&mut items, y, "Model", note);
                items.push(Item::Field { r: rect(x0, y + p(22.0), x1, y + p(22.0) + fh), edit: E_MODEL, button: Some((Glyph::Chevron, Hot::Drop)) });
                items.push(link("Skip for now", Hot::Skip));
                items.push(primary("Continue"));
                if let Some(list) = self.list_item(&items, by - p(8.0)) {
                    items.push(list);
                }
            }
            Step::Tips => {
                hero(&mut items, p(44.0));
                let name = self.text(E_NAME);
                let title = if name.is_empty() { "You're all set!".to_string() } else { format!("You're all set, {name}!") };
                items.push(Item::Text { r: rect(x0, p(178.0), x1, p(216.0)), s: title, font: F::Hero, color: t.text, align: windows::Win32::Graphics::Gdi::DT_CENTER });
                let key = hotkey::current_label(hotkey::Which::Main);
                let voice = hotkey::current_label(hotkey::Which::Voice);
                let tap = if key.is_empty() { "Click the tray fox".to_string() } else { format!("Tap {key}") };
                let mut rows = vec![(tap.as_str(), "Quick bar: type a request"), ("Double-tap", "Full chat with history"), ("Hold", "Talk; let go to send")];
                if !voice.is_empty() {
                    rows.push((voice.as_str(), "Hold or tap to talk"));
                }
                let (top, rh) = (p(232.0), if rows.len() > 3 { p(44.0) } else { p(50.0) });
                let n = rows.len() as i32;
                items.push(Item::Panel { r: rect(x0, top, x1, top + rh * n) });
                for (i, (k, what)) in rows.iter().enumerate() {
                    let y = top + i as i32 * rh;
                    if i > 0 {
                        items.push(Item::Rule { r: rect(x0 + p(1.0), y, x1 - p(1.0), y + 1) });
                    }
                    items.push(Item::Text { r: rect(x0 + p(16.0), y, x0 + p(170.0), y + rh), s: k.to_string(), font: F::Semi, color: ACCENT_TEXT, align: DT_LEFT });
                    items.push(Item::Text { r: rect(x0 + p(170.0), y, x1 - p(16.0), y + rh), s: what.to_string(), font: F::Label, color: t.text, align: DT_LEFT });
                }
                let more = if !self.skipped && (self.s.has_key || !self.text(E_KEY).is_empty()) {
                    "Settings are in my tray menu, or type /settings in the chat."
                } else {
                    "Add a model key whenever you're ready: right-click my tray icon → Settings, or type /settings in the chat."
                };
                items.push(Item::Center { r: rect(x0, top + rh * n + p(16.0), x1, top + rh * n + p(60.0)), s: more.into(), font: F::Small, color: t.muted });
                items.push(link("Back", Hot::Back));
                items.push(primary("Done"));
            }
        }
        items
    }

    fn list_item(&self, items: &[Item<Hot>], bottom: i32) -> Option<Item<Hot>> {
        let d = self.drop.as_ref()?;
        let field = items.iter().find_map(|it| match it {
            Item::Field { r, edit, .. } if *edit == E_MODEL => Some(*r),
            _ => None,
        })?;
        let p = |x: f64| self.c.px(x);
        let rows = self.rows();
        let row_h = p(30.0);
        let want = (rows.len().max(2) as i32) * row_h + p(8.0);
        let below = bottom - (field.bottom + p(4.0));
        let above = field.top - p(4.0) - p(56.0);
        let r = if want <= below || below >= above {
            rect(field.left, field.bottom + p(4.0), field.right, field.bottom + p(4.0) + want.min(below))
        } else {
            rect(field.left, field.top - p(4.0) - want.min(above), field.right, field.top - p(4.0))
        };
        let empty = if self.found.is_empty() { "Paste your key to see the models. You can also type a model id." } else { "No model matches. Keep typing to use it anyway." };
        Some(Item::List { r, rows, sel: d.sel, first: d.first, row_h, empty: empty.into(), hot: Hot::Row })
    }
}

/// A short fingerprint of a typed key (the text itself is not kept).
fn signature_of(key: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

unsafe extern "system" fn welcome_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
        WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_MOUSEWHEEL, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_PAINT, WM_SETCURSOR,
    };
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => ctl_color(wp, COLORS.with(Cell::get)),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            // SAFETY: standard paint cycle on our own window.
            let dc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            with(|w| w.c.paint(dc, &w.items, w.hover, w.pressed, w.c.focused(), &w.images));
            // SAFETY: matches BeginPaint.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let caption = with(|w| caption_hit(hwnd, lp, w.c.px(TITLE_H), |x, y| w.c.hit(&w.items, x, y).is_some())).flatten();
            // SAFETY: default hit testing elsewhere.
            caption.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        WM_COMMAND => {
            let code = (wp.0 >> 16) as u32;
            let id = (wp.0 & 0xFFFF).wrapping_sub(EDIT_ID);
            match code {
                EN_CHANGE if !programmatic() => {
                    with(|w| w.changed(id));
                }
                EN_SETFOCUS => {
                    with(|w| w.c.invalidate());
                }
                EN_KILLFOCUS => {
                    with(|w| {
                        if (id == E_BASE || id == E_KEY) && w.visible && w.step == Step::Model {
                            w.probe_if_changed();
                        }
                        w.c.invalidate();
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_FORM_KEY => {
            let action = with(|w| {
                let edit = w.c.edit_index(HWND(lp.0 as *mut _));
                w.form_key(wp.0 as u16, edit)
            })
            .flatten();
            let handled = action.is_some();
            act(action);
            LRESULT(isize::from(handled))
        }
        WM_KEYDOWN => {
            act(with(|w| w.form_key(wp.0 as u16, None)).flatten());
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = client_cursor(hwnd);
            with(|w| {
                w.c.track_leave();
                let h = w.c.hit(&w.items, x, y);
                if h != w.hover {
                    w.hover = h;
                    w.c.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|w| {
                w.c.left();
                if w.hover.take().is_some() {
                    w.c.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = client_cursor(hwnd);
            let focus = with(|w| {
                let h = w.c.hit(&w.items, x, y);
                if w.drop.is_some() && !matches!(h, Some(Hot::Row(_) | Hot::Drop)) && !w.c.on_list(&w.items, x, y) {
                    w.close_drop();
                }
                w.pressed = w.c.hit(&w.items, x, y);
                w.c.invalidate();
                if w.pressed.is_none() { w.c.field_at(&w.items, x, y).map(|i| w.c.edits[i]) } else { None }
            })
            .flatten();
            if let Some(e) = focus {
                focus_edit(e);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = client_cursor(hwnd);
            let action = with(|w| {
                let h = w.c.hit(&w.items, x, y);
                let pr = w.pressed.take();
                w.c.invalidate();
                match h {
                    Some(h) if Some(h) == pr => w.click(h),
                    _ => None,
                }
            })
            .flatten();
            act(action);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with(|w| w.scroll_drop(-delta.signum() * 3));
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (x, y) = client_cursor(hwnd);
            let hand = with(|w| w.c.hit(&w.items, x, y).is_some()).unwrap_or(false);
            if set_cursor(hand, lp) {
                return LRESULT(1);
            }
            // SAFETY: default handling (the EDITs set their own I-beam).
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_DPICHANGED => {
            with(|w| {
                w.c.dpi_changed(wp, lp);
                w.relayout();
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            act(with(|w| w.click(Hot::Close)).flatten());
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_fingerprint_is_stable_and_not_the_key() {
        assert_eq!(signature_of("sk-1"), signature_of("sk-1"));
        assert_ne!(signature_of("sk-1"), signature_of("sk-2"));
        assert!(!signature_of("sk-1").to_string().contains("sk-1"));
    }
}
