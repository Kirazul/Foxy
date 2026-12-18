//! The speech bubble: a small click-through layered window on the screen-centre side of Foxy, typed out at
//! 14 ms per character. It only shows while Foxy sits still; it hides while he moves and comes back after.
//!
//! While the user talks to Foxy with the chat closed, it shows "Listening…" with small live level bars instead,
//! then a short wait while the words are turned into text.

use std::cell::RefCell;
use std::time::Instant;

use foxy_core::Rect;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SetWindowPos, ShowWindow, WM_MOUSEACTIVATE, WM_NCHITTEST, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::edge::Edge;
use crate::gfx::{self, RectF};
use crate::overlay::Anchor;
use crate::text::{self, Wrapped};
use crate::win::{self, Dib, Font};
use crate::ui;

/// Milliseconds per typed character.
const TYPE_MS: f64 = 14.0;
/// Fade-in length.
const FADE_MS: f64 = 160.0;
const BG: u32 = crate::theme::BUBBLE.surface;
const FG: u32 = crate::theme::BUBBLE.text;
const BORDER: u32 = crate::theme::BUBBLE.border;
/// The level bars (the bubble is always light).
const BARS: u32 = crate::theme::ACCENT_PRESSED;
/// How tall each level bar may grow, as a share of the line.
const BAR_SHAPE: [f32; 4] = [0.55, 1.0, 0.8, 0.45];
/// The bars move at about this many frames a second.
const BAR_FPS: u128 = 20;

/// What the bubble shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Foxy's words, typed out.
    Words,
    /// The user is talking: "Listening…" and the level bars.
    Listening,
    /// The take is being transcribed.
    Transcribing,
}

struct Layout {
    wrapped: Wrapped,
    /// Window rect on screen (content plus shadow margin).
    win: Rect,
    /// The bubble body inside the window.
    body: RectF,
    /// Where the level bars go (listening only).
    bars: Option<RectF>,
    radius: f32,
    pad: (i32, i32),
    shadow: (f32, f32),
    /// The tail pointing at Foxy: base centre, outward direction, half width, length.
    tail: ((f32, f32), (f32, f32), f32, f32),
    /// Shadow, border, body and tail: painted once per layout, so a typing frame only draws text.
    base: Option<Vec<u32>>,
    /// What the window shows now (characters, opacity, bars frame), so a tick that changes none draws nothing.
    shown: Option<(usize, u8, u32)>,
}

struct Bubble {
    hwnd: HWND,
    dpi: u32,
    /// The language the font was made for (it picks the face).
    font_lang: foxy_core::i18n::Lang,
    font: Option<Font>,
    text: String,
    anchor: Option<Anchor>,
    /// The lane the current layout was placed for.
    placed_for: Option<(Edge, Rect)>,
    layout: Option<Layout>,
    dib: Option<Dib>,
    /// When typing started (None until first shown).
    typing_since: Option<Instant>,
    shown_chars: usize,
    fade_since: Option<Instant>,
    visible: bool,
    /// Hidden while the approval card is up.
    suppressed: bool,
    mode: Mode,
    /// The bars' height share, 0..1, eased towards the live level.
    level: f32,
}

thread_local! {
    static STATE: RefCell<Option<Bubble>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Bubble) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn init() -> anyhow::Result<()> {
    let cls = ui::register_class("FoxyFaceBubble", Some(bubble_proc));
    let hwnd = ui::create(
        &cls,
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
        WS_POPUP,
    )?;
    win::exclude_from_capture(hwnd);
    win::dwm_plain(hwnd);
    crate::guard::register(hwnd, "speech bubble", crate::guard::Kind::Layered, || with(|b| b.visible), || say(""));
    STATE.with(|s| {
        *s.borrow_mut() = Some(Bubble {
            hwnd,
            dpi: 96,
            font_lang: foxy_core::i18n::Lang::Auto,
            font: None,
            text: String::new(),
            anchor: None,
            placed_for: None,
            layout: None,
            dib: None,
            typing_since: None,
            shown_chars: 0,
            fade_since: None,
            visible: false,
            suppressed: false,
            mode: Mode::Words,
            level: 0.0,
        })
    });
    Ok(())
}

pub fn destroy() {
    if let Some(hwnd) = with(|b| b.hwnd) {
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Show `text` (typed out) next to Foxy; "" hides the bubble.
pub fn say(text: &str) {
    show(text, Mode::Words);
}

/// The user is talking to Foxy: "Listening…" with live level bars.
pub fn listening() {
    show(foxy_core::i18n::t(foxy_core::i18n::Msg::Listening), Mode::Listening);
}

/// The take is being turned into text.
pub fn transcribing() {
    // What the bubble says while a take is being turned into text.
    show(foxy_core::i18n::t(foxy_core::i18n::Msg::OneMoment), Mode::Transcribing);
}

/// The bubble shows a take ("Listening…" or the wait after it).
pub fn in_voice() -> bool {
    with(|b| b.mode != Mode::Words).unwrap_or(false)
}

/// The take is over. Clears "Listening…" (or the wait after it) unless Foxy already said something else.
/// Returns true when it did.
pub fn end_voice() -> bool {
    let voice = with(|b| b.mode != Mode::Words).unwrap_or(false);
    if voice {
        say("");
    }
    voice
}

fn show(text: &str, mode: Mode) {
    with(|b| {
        if b.mode == mode && mode != Mode::Words {
            return; // already showing it
        }
        b.mode = mode;
        b.level = 0.0;
        b.text = text.trim().to_string();
        b.typing_since = None;
        b.shown_chars = 0;
        b.layout = None;
        b.placed_for = None;
        if b.text.is_empty() {
            b.hide();
        } else {
            b.update();
        }
    });
    ui::wake();
}

/// Foxy moved (None while moving or away).
pub fn set_anchor(a: Option<Anchor>) {
    with(|b| {
        b.anchor = a;
        match a {
            None => b.hide(),
            Some(a) if b.placed_for != Some((a.edge, a.lane)) => {
                b.layout = None;
                b.update();
            }
            Some(_) => b.update(),
        }
    });
    ui::wake();
}

/// Hide while the approval card is up.
pub fn set_suppressed(on: bool) {
    with(|b| {
        b.suppressed = on;
        if on { b.hide() } else { b.update() }
    });
    ui::wake();
}

/// Advance typing and fading. Returns true while either is running.
pub fn tick(now: Instant) -> bool {
    with(|b| b.tick(now)).unwrap_or(false)
}

/// Top-left of a `w`×`h` box on the screen-centre side of Foxy, clamped to the work area.
pub fn place_near(a: &Anchor, w: i32, h: i32) -> (i32, i32) {
    let gap = win::scale(10.0, a.dpi);
    let margin = win::scale(6.0, a.dpi);
    let p = &a.pose;
    let (x, y) = match a.edge {
        Edge::Right => (p.x - w - gap, p.y + p.h / 10),
        Edge::Left => (p.x + p.w + gap, p.y + p.h / 10),
        Edge::Bottom => (p.x + p.w / 2 - w / 2, p.y - h - gap),
        Edge::Top => (p.x + p.w / 2 - w / 2, p.y + p.h + gap),
    };
    let wa = &a.work;
    let cx = x.clamp(wa.x + margin, (wa.x + wa.w - w - margin).max(wa.x + margin));
    let cy = y.clamp(wa.y + margin, (wa.y + wa.h - h - margin).max(wa.y + margin));
    (cx, cy)
}

impl Bubble {
    fn hide(&mut self) {
        if self.visible {
            // SAFETY: our own window.
            unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
            self.visible = false;
        }
    }

    /// Show (or re-place) the bubble if there is text, a settled Foxy, and no card.
    fn update(&mut self) {
        let Some(anchor) = self.anchor else { return };
        if self.text.is_empty() || self.suppressed {
            self.hide();
            return;
        }
        if self.layout.is_none() {
            self.layout = self.make_layout(&anchor);
            self.placed_for = Some((anchor.edge, anchor.lane));
        }
        if self.typing_since.is_none() {
            self.typing_since = Some(Instant::now());
            self.shown_chars = 0;
        }
        let first = !self.visible;
        if first {
            self.fade_since = Some(Instant::now());
        }
        self.render();
        if first && self.layout.is_some() {
            // SAFETY: our own window; top-most without activation.
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE);
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
    }

    fn make_layout(&mut self, a: &Anchor) -> Option<Layout> {
        if self.font.is_none() || self.dpi != a.dpi || self.font_lang != win::font_key() {
            self.dpi = a.dpi;
            self.font_lang = win::font_key();
            self.font = Some(Font::serif(14.5, 400, a.dpi));
        }
        let font = self.font.as_ref()?.0;
        let px = |d: f64| win::scale(d, a.dpi);
        let pad = (px(12.0), px(8.0));
        let max_text = px(320.0) - 2 * pad.0;
        let measure = Dib::new(1, 1)?;
        let wrapped = text::wrap(measure.dc, font, &self.text, max_text);
        let meter = if self.mode == Mode::Listening { px(8.0) + px(20.0) } else { 0 };
        let (bw, bh) = (wrapped.w + meter + 2 * pad.0, wrapped.h() + 2 * pad.1);
        let m = px(18.0);
        let (x, y) = place_near(a, bw, bh);
        let body = RectF::new(m as f32, m as f32, bw as f32, bh as f32);
        let radius = px(14.0) as f32;
        // The tail sits on the side facing Foxy, aimed at his head where possible.
        let along = |lo: f32, len: f32, want: f32| {
            let (min, max) = (lo + radius + px(4.0) as f32, lo + len - radius - px(4.0) as f32);
            if min > max { lo + len / 2.0 } else { want.clamp(min, max) }
        };
        let head = (a.pose.x + a.pose.w / 2 - (x - m), a.pose.y + a.pose.h / 5 - (y - m));
        let (base, dir) = match a.edge {
            Edge::Right => ((body.x + body.w, along(body.y, body.h, body.y + px(18.0) as f32)), (1.0, 0.0)),
            Edge::Left => ((body.x, along(body.y, body.h, body.y + px(18.0) as f32)), (-1.0, 0.0)),
            Edge::Bottom => ((along(body.x, body.w, head.0 as f32), body.y + body.h), (0.0, 1.0)),
            Edge::Top => ((along(body.x, body.w, head.0 as f32), body.y), (0.0, -1.0)),
        };
        let bars = (meter > 0).then(|| {
            let line = (wrapped.h() as f32).min(px(20.0) as f32);
            RectF::new(body.x + (bw - pad.0 - px(20.0)) as f32, body.y + (bh as f32 - line) / 2.0, px(20.0) as f32, line)
        });
        Some(Layout {
            bars,
            wrapped,
            win: Rect::new(x - m, y - m, bw + 2 * m, bh + 2 * m),
            body,
            radius,
            pad,
            shadow: (px(3.0) as f32, px(12.0) as f32),
            tail: (base, dir, px(7.0) as f32, px(7.0) as f32),
            base: None,
            shown: None,
        })
    }

    fn render(&mut self) {
        let started = Instant::now();
        let opacity = self.opacity();
        let Some(l) = self.layout.as_mut() else { return };
        let total = l.wrapped.chars();
        let chars = match self.typing_since {
            Some(_) if self.mode != Mode::Words => total,
            Some(t0) => ((t0.elapsed().as_secs_f64() * 1000.0 / TYPE_MS) as usize + 1).min(total),
            None => total,
        };
        // The bars move a few times a second, so a listening bubble costs little.
        let frame = match (l.bars, self.typing_since) {
            (Some(_), Some(t0)) => (t0.elapsed().as_millis() * BAR_FPS / 1000) as u32,
            _ => 0,
        };
        self.shown_chars = chars;
        if self.dib.as_ref().is_none_or(|d| d.w != l.win.w || d.h != l.win.h) {
            self.dib = Dib::new(l.win.w, l.win.h);
            l.shown = None;
        }
        let Some(dib) = self.dib.as_mut() else {
            crate::guard::presented(self.hwnd, false);
            return;
        };
        match l.shown {
            Some((c, o, f)) if c == chars && o == opacity && f == frame => return,
            // Only the fade moved: the window keeps its pixels, the overall opacity changes.
            Some((c, _, f)) if c == chars && f == frame => {}
            _ => {
                let base = l.base.get_or_insert_with(|| paint_base(l.win.w, l.win.h, l.body, l.radius, l.shadow, l.tail));
                dib.px().copy_from_slice(base);
                if let Some(font) = self.font.as_ref() {
                    text::draw_wrapped(
                        dib.dc,
                        font.0,
                        &l.wrapped,
                        l.body.x as i32 + l.pad.0,
                        l.body.y as i32 + l.pad.1,
                        FG,
                        chars,
                    );
                }
                gfx::restore_alpha(dib.px(), base);
                if let Some(bars) = l.bars {
                    self.level += (crate::popup::level_share() - self.level) * 0.45;
                    paint_bars(dib.px(), l.win.w, l.win.h, bars, self.level, frame);
                }
            }
        }
        let ok = dib.present(self.hwnd, l.win.x, l.win.y, opacity);
        crate::guard::presented_at(self.hwnd, ok, opacity);
        l.shown = Some((chars, opacity, frame));
        crate::perf::frame("bubble", started);
    }

    fn opacity(&self) -> u8 {
        match self.fade_since {
            Some(t0) => {
                let t = (t0.elapsed().as_secs_f64() * 1000.0 / FADE_MS).clamp(0.0, 1.0);
                (crate::anim::EASE_OUT.ease(t) * 255.0).round() as u8
            }
            None => 255,
        }
    }

    fn tick(&mut self, now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        let Some(l) = self.layout.as_ref() else { return false };
        let total = l.wrapped.chars();
        let typing = self.shown_chars < total;
        let fading = self.fade_since.is_some_and(|t0| now.saturating_duration_since(t0).as_secs_f64() * 1000.0 < FADE_MS);
        let listening = self.mode == Mode::Listening;
        if typing || fading || self.fade_since.is_some() || listening {
            self.render();
        }
        if !fading {
            self.fade_since = None;
        }
        self.shown_chars < total || self.fade_since.is_some() || listening
    }
}

/// Pure: the height share (0..1) of bar `i` for a level share and an animation frame. Silence keeps a low
/// resting row; speech lifts the middle bars most, with a little movement so it reads as live.
fn bar_height(i: usize, level: f32, frame: u32) -> f32 {
    let wobble = 0.8 + 0.2 * ((frame as f32 * 0.9 + i as f32 * 1.7).sin());
    (0.22 + 0.78 * level.clamp(0.0, 1.0) * BAR_SHAPE[i % BAR_SHAPE.len()] * wobble).clamp(0.22, 1.0)
}

/// The level bars in `r`, centred vertically, rounded.
fn paint_bars(px: &mut [u32], w: i32, h: i32, r: RectF, level: f32, frame: u32) {
    let n = BAR_SHAPE.len();
    let gap = r.w / (n as f32 * 2.2);
    let bw = (r.w - gap * (n as f32 - 1.0)) / n as f32;
    for i in 0..n {
        let bh = (r.h * bar_height(i, level, frame)).max(bw);
        let bar = RectF::new(r.x + i as f32 * (bw + gap), r.y + (r.h - bh) / 2.0, bw, bh);
        gfx::fill_round_rect(px, w, h, bar, bw / 2.0, BARS, 1.0);
    }
}

/// The bubble without its text: soft shadow, border, body and the tail pointing at Foxy.
fn paint_base(w: i32, h: i32, body: RectF, radius: f32, shadow: (f32, f32), tail: ((f32, f32), (f32, f32), f32, f32)) -> Vec<u32> {
    let mut px = vec![0u32; (w.max(1) * h.max(1)) as usize];
    gfx::shadow(&mut px, w, h, body, radius, shadow.0, shadow.1, 0x000000, 0.18);
    let ((bx, by), (dx, dy), hw, len) = tail;
    let tri = |inset: f32| {
        // Base pushed into the body, tip pulled back by the border width.
        let (cx, cy) = (bx - dx * 2.0, by - dy * 2.0);
        let (tx, ty) = (-dy, dx);
        let k = hw - inset;
        vec![
            (cx + tx * k, cy + ty * k),
            (bx + dx * (len - inset * 1.4), by + dy * (len - inset * 1.4)),
            (cx - tx * k, cy - ty * k),
        ]
    };
    gfx::fill_round_rect(&mut px, w, h, body, radius, BORDER, 1.0);
    gfx::fill_polygon(&mut px, w, h, &tri(0.0), BORDER, 1.0);
    let inner = RectF::new(body.x + 1.0, body.y + 1.0, body.w - 2.0, body.h - 2.0);
    gfx::fill_round_rect(&mut px, w, h, inner, radius - 1.0, BG, 1.0);
    gfx::fill_polygon(&mut px, w, h, &tri(1.0), BG, 1.0);
    px
}

unsafe extern "system" fn bubble_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_rest_low_in_silence_and_rise_with_the_voice() {
        for f in 0..40 {
            for i in 0..BAR_SHAPE.len() {
                let quiet = bar_height(i, 0.0, f);
                let loud = bar_height(i, 1.0, f);
                assert!((0.22..=0.23).contains(&quiet), "silence rests low: {quiet}");
                assert!(loud > 0.4 && loud <= 1.0, "speech lifts every bar: {loud}");
            }
            assert!(bar_height(1, 1.0, f) > bar_height(3, 1.0, f), "the middle bars rise most");
        }
    }
}
