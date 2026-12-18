//! The first-run welcome window: Foxy says hi and asks the user's name, offers to connect a model (the provider
//! list: browser sign-in, API key, a server on this PC or a custom endpoint, then the model; skippable), then
//! shows how to call him. Same look, form kit and connect area ([`Connect`]) as Settings.
//!
//! The name is stored with [`win::state_set`] (`HKCU\Software\Foxy\UserName`, not a secret); the model settings
//! travel to the app in [`FaceEvent::Welcome`], which saves them like the Settings window does.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::DT_LEFT;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};

use foxy_core::i18n::{Msg, t, tf};

use crate::assets::{self, Art, Image};
use crate::connect::{CHot, Connect, TIMER as CONNECT_TIMER};
use crate::settings::{
    ACCENT_TEXT, Btn, Chrome, Colors, EDIT_ID, F, Glyph, Item, WM_FORM_KEY, caption_hit, client_cursor, ctl_color,
    edit_text, focus_edit, key_down, programmatic, rect, set_cue, set_cursor, set_text,
};
use crate::theme;
use crate::win;
use crate::{FaceEvent, ModelList, Secret, Settings, hotkey, ui};

const SIZE: (f64, f64) = (420.0, 640.0);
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
    /// "See it work first": a scripted run in the chat, no key needed.
    Demo,
    C(CHot),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Name,
    Model,
    Tips,
}

struct Window {
    c: Chrome,
    visible: bool,
    step: Step,
    s: Settings,
    connect: Connect,
    /// "Skip for now" was chosen: no model settings are sent.
    skipped: bool,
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
    let c = Chrome::new("FoxyFaceWelcome", t(Msg::WelcomeTitle), Some(welcome_proc), &PASSWORDS, &COLORS)?;
    crate::guard::register(c.hwnd, "welcome window", crate::guard::Kind::Painted, || with(|w| w.visible), hide);
    STATE.with(|s| {
        *s.borrow_mut() = Some(Window {
            c,
            visible: false,
            step: Step::Name,
            s: Settings::default(),
            connect: Connect::new(E_BASE, E_KEY, E_MODEL),
            skipped: false,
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
    with(|w| {
        w.connect.stop_wait(&w.c);
        w.c.destroy();
    });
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
        if w.visible && w.connect.models(&w.c, list) {
            w.relayout();
        }
    });
}

/// A browser sign-in finished: on success the key is in the field and the window comes back to the front.
pub fn signed_in(id: u32, result: &Result<Secret, String>) {
    let front = with(|w| {
        if !w.visible {
            return None;
        }
        let got = w.connect.signed_in(&w.c, id, result);
        w.relayout();
        got.then_some(w.c.hwnd)
    })
    .flatten();
    if let Some(hwnd) = front {
        win::force_foreground(hwnd, None);
    }
}

/// Local model servers that answered.
pub fn local(found: &[String]) {
    with(|w| {
        w.connect.local(found);
        if w.visible {
            w.relayout();
        }
    });
}

/// The interface language changed: new title, fonts and words.
pub fn relanguage() {
    with(|w| {
        w.c.relanguage(t(Msg::WelcomeTitle));
        set_cue(w.c.edits[E_NAME], t(Msg::FirstNameCue));
        w.connect.relanguage(&w.c);
        if w.visible {
            w.relayout();
        }
    });
}

fn hide() {
    with(|w| {
        w.visible = false;
        w.connect.stop_wait(&w.c);
        w.connect.close_drop();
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
        // Only a new choice changes the model setup; an existing setup is never touched from here unless the user
        // picked something (Settings is the place to change it).
        let chose = !w.skipped && !w.connect.picking && w.connect.ready(&w.c) && w.connect.dirty(&w.c);
        // Finishing this step after reading what is sent where counts as agreeing to it (Settings asks again when
        // the provider changes).
        let settings = chose.then(|| {
            let s = w.connect.fill(&w.c, w.s.clone());
            let host = crate::settings::data_host(&s.base_url).unwrap_or_default();
            Settings { disclosed: host, ..s }
        });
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
        set_cue(e[E_NAME], t(Msg::FirstNameCue));
        self.connect.load(&self.c, &s);
        self.skipped = false;
        self.step = Step::Name;
        self.s = s;
    }

    fn text(&self, i: usize) -> String {
        edit_text(self.c.edits[i]).trim().to_string()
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
            Step::Model => !self.connect.picking && self.connect.ready(&self.c),
            Step::Tips => true,
        }
    }

    fn go(&mut self, step: Step) -> Option<Action> {
        if step == Step::Model {
            self.skipped = false;
        }
        self.step = step;
        self.connect.close_drop();
        self.relayout();
        match step {
            Step::Name => Some(Action::Focus(self.c.edits[E_NAME])),
            Step::Model => {
                // SAFETY: no field yet while the provider list shows; keys go to our own window.
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.c.hwnd));
                }
                Some(Action::None)
            }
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
                self.connect.probe_if_changed(&self.c);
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
            Hot::Demo => {
                ui::emit(FaceEvent::Demo);
                Some(Action::None)
            }
            Hot::Skip => {
                self.connect.stop_wait(&self.c);
                set_text(self.c.edits[E_KEY], "");
                let a = self.go(Step::Tips);
                self.skipped = true;
                self.relayout();
                a
            }
            Hot::C(ch) => {
                let focus = self.connect.click(&self.c, ch).filter(|_| !matches!(ch, CHot::Row(_)));
                self.relayout();
                if self.connect.dropping() {
                    self.connect.keep_sel_visible(&self.c, &self.items);
                    self.relayout();
                }
                focus.map(|i| Action::Focus(self.c.edits[i]))
            }
        }
    }

    fn form_key(&mut self, vk: u16, edit: Option<usize>) -> Option<Action> {
        if self.step == Step::Model && self.connect.form_key(&self.c, &self.items, vk, edit).is_some() {
            self.relayout();
            self.connect.keep_sel_visible(&self.c, &self.items);
            self.relayout();
            return Some(Action::None);
        }
        if vk == VK_RETURN.0 {
            return self.next();
        }
        if vk == VK_ESCAPE.0 {
            if self.connect.waiting() {
                self.connect.stop_wait(&self.c);
                self.connect.note = None;
                self.relayout();
                return Some(Action::None);
            }
            return self.click(Hot::Close);
        }
        if vk == VK_TAB.0 {
            if self.connect.close_drop() {
                self.relayout();
            }
            if edit.is_some_and(|e| e == E_BASE || e == E_KEY) {
                self.connect.probe_if_changed(&self.c);
                self.relayout();
            }
            return Some(self.c.next_edit(edit, key_down(VK_SHIFT)).map_or(Action::None, |n| Action::Focus(self.c.edits[n])));
        }
        None
    }

    fn changed(&mut self, i: usize) {
        if i != E_NAME {
            self.connect.changed(&self.c, i);
        }
        self.relayout();
        if self.connect.dropping() {
            self.connect.keep_sel_visible(&self.c, &self.items);
            self.relayout();
        }
    }

    fn relayout(&mut self) {
        self.images();
        self.items = self.layout();
        let dropping = self.connect.dropping();
        self.c.sync_edits(&self.items, |i| dropping && i != E_MODEL);
        self.c.invalidate();
    }

    fn layout(&self) -> Vec<Item<Hot>> {
        let th = self.c.theme;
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
                items.push(Item::Text { r: rect(x0, p(188.0), x1, p(226.0)), s: t(Msg::HiImFoxy).into(), font: F::Hero, color: th.text, align: windows::Win32::Graphics::Gdi::DT_CENTER });
                let intro = t(Msg::Intro);
                // Longer languages take a line more: what follows moves down with it.
                let ih = self.c.para_h(F::Label, intro, x1 - x0).max(p(60.0));
                items.push(Item::Center { r: rect(x0, p(236.0), x1, p(236.0) + ih), s: intro.into(), font: F::Label, color: th.secondary });
                let y = p(254.0) + ih;
                items.push(Item::Text { r: rect(x0, y, x1, y + p(20.0)), s: t(Msg::CallYou).into(), font: F::Semi, color: th.text, align: DT_LEFT });
                items.push(Item::Field { r: rect(x0, y + p(26.0), x1, y + p(66.0)), edit: E_NAME, button: None });
                items.push(link(t(Msg::SeeItWork), Hot::Demo));
                items.push(primary(t(Msg::Continue)));
            }
            Step::Model => {
                items.push(Item::Image { x: x0, y: p(54.0), slot: AVATAR });
                let name = self.text(E_NAME);
                let title = if name.is_empty() { t(Msg::ConnectBrain).to_string() } else { tf(Msg::NiceToMeet, &[("name", &name)]) };
                items.push(Item::Text { r: rect(x0 + p(52.0), p(54.0), x1, p(94.0)), s: title, font: F::Title, color: th.text, align: DT_LEFT });
                let why = t(if self.connect.picking { Msg::ThinkWith } else { Msg::KeyStaysHere });
                items.push(Item::Para { r: rect(x0, p(104.0), x1, p(144.0)), s: why.into(), font: F::Label, color: th.secondary });
                self.connect.layout(&self.c, &mut items, (x0, x1, p(150.0), by - p(10.0)), Hot::C);
                items.push(link(t(Msg::SkipForNow), Hot::Skip));
                items.push(primary(t(Msg::Continue)));
                if let Some(list) = self.connect.list_item(&self.c, &items, p(100.0), by - p(8.0), |i| Hot::C(CHot::Row(i))) {
                    items.push(list);
                }
            }
            Step::Tips => {
                hero(&mut items, p(44.0));
                let name = self.text(E_NAME);
                let title = if name.is_empty() { t(Msg::AllSet).to_string() } else { tf(Msg::AllSetName, &[("name", &name)]) };
                items.push(Item::Text { r: rect(x0, p(178.0), x1, p(216.0)), s: title, font: F::Hero, color: th.text, align: windows::Win32::Graphics::Gdi::DT_CENTER });
                let key = hotkey::current_label(hotkey::Which::Main);
                let voice = hotkey::current_label(hotkey::Which::Voice);
                let tap = if key.is_empty() { t(Msg::ClickTrayFox).to_string() } else { tf(Msg::TapKey, &[("key", &key)]) };
                let mut rows = vec![(tap.as_str(), t(Msg::QuickBar)), (t(Msg::DoubleTap), t(Msg::FullChat)), (t(Msg::Hold), t(Msg::TalkLetGo))];
                if !voice.is_empty() {
                    rows.push((voice.as_str(), t(Msg::HoldOrTap)));
                }
                let (top, rh) = (p(232.0), if rows.len() > 3 { p(44.0) } else { p(50.0) });
                let n = rows.len() as i32;
                items.push(Item::Panel { r: rect(x0, top, x1, top + rh * n) });
                // The gesture column is as wide as its longest entry (within reason).
                let kw = rows.iter().map(|(k, _)| self.c.text_w(F::Semi, k)).max().unwrap_or(0).clamp(p(120.0), (x1 - x0) * 11 / 20) + p(28.0);
                for (i, (k, what)) in rows.iter().enumerate() {
                    let y = top + i as i32 * rh;
                    if i > 0 {
                        items.push(Item::Rule { r: rect(x0 + p(1.0), y, x1 - p(1.0), y + 1) });
                    }
                    items.push(Item::Text { r: rect(x0 + p(16.0), y, x0 + kw, y + rh), s: k.to_string(), font: F::Semi, color: ACCENT_TEXT, align: DT_LEFT });
                    items.push(Item::Text { r: rect(x0 + kw, y, x1 - p(16.0), y + rh), s: what.to_string(), font: F::Label, color: th.text, align: DT_LEFT });
                }
                let connected = !self.skipped && (self.s.has_key || self.connect.ready(&self.c));
                let more = t(if connected { Msg::SettingsWhere } else { Msg::AddKeyLater });
                let y = top + rh * n + p(16.0);
                let mh = self.c.para_h(F::Small, more, x1 - x0);
                items.push(Item::Center { r: rect(x0, y, x1, y + mh), s: more.into(), font: F::Small, color: th.muted });
                // What leaves this PC, and to whom, before the first request.
                if connected {
                    let base = self.connect.fill(&self.c, self.s.clone()).base_url;
                    let note = match crate::settings::data_host(&base) {
                        Some(host) => tf(Msg::DataSentTo, &[("host", &host)]),
                        None => t(Msg::DataStaysHere).to_string(),
                    };
                    let nh = self.c.para_h(F::Small, &note, x1 - x0);
                    let ny = (y + mh + p(10.0)).min(by - p(12.0) - nh);
                    items.push(Item::Center { r: rect(x0, ny, x1, ny + nh), s: note, font: F::Small, color: th.secondary });
                }
                items.push(link(t(Msg::Back), Hot::Back));
                items.push(primary(t(Msg::Done)));
            }
        }
        items
    }

}

unsafe extern "system" fn welcome_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_COMMAND, WM_TIMER, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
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
            let done = with(|w| w.c.paint(dc, &w.items, w.hover, w.pressed, w.c.focused(), &w.images)).unwrap_or(false);
            // SAFETY: matches BeginPaint.
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            crate::guard::report_paint(hwnd, done);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let caption = with(|w| caption_hit(hwnd, lp, w.c.px(TITLE_H), |x, y| w.c.hit(&w.items, x, y).is_some())).flatten();
            // SAFETY: default hit testing elsewhere.
            caption.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        WM_TIMER if wp.0 == CONNECT_TIMER => {
            with(|w| {
                if w.connect.tick(&w.c) {
                    w.relayout();
                }
            });
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            let got = with(|w| {
                let got = w.connect.clipboard(&w.c);
                if got {
                    w.relayout();
                }
                got
            })
            .unwrap_or(false);
            if got {
                // Back to Foxy, with the key filled in.
                win::force_foreground(hwnd, None);
            }
            LRESULT(0)
        }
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
                            w.connect.probe_if_changed(&w.c);
                            w.relayout();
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
                if w.connect.dropping() && !matches!(h, Some(Hot::C(CHot::Row(_) | CHot::Drop))) && !w.c.on_list(&w.items, x, y) {
                    w.connect.close_drop();
                    w.relayout();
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
            with(|w| {
                w.connect.wheel(&w.c, &w.items, -delta.signum() * 3);
                w.relayout();
            });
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
