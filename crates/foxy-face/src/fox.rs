//! The fox takes the pointer: hover, click, drag, right-click. Only the fox himself, nothing around him.
//!
//! The lane he is drawn in stays click-through (with the DirectComposition presenter it can't pass clicks on to
//! other apps any other way). Over him sits a small layered window shaped like the visible part of his sprite:
//! its pixels are alpha 1 where he is drawn and 0 elsewhere, so it takes clicks exactly on the fox, is
//! invisible, and the clicks around him reach the apps underneath.
//!
//! - Hover: he looks at the pointer (Curious), with a hand cursor.
//! - Click: a happy duck-and-pop, then the chat opens (during a task it shows what he does and Stop).
//! - Drag: you pick him up; he dangles from where you hold him and swings with the motion. Let go and he dives
//!   into the nearest screen edge (of any monitor) and snaps there; that place is saved for next time.
//! - Right-click: Talk, Settings, Hide for 1 hour, (Stop during a task), Quit.
//!
//! The window exists only while it may take clicks ([`hit::may_take_clicks`]): never in the way of Foxy's own
//! pointer or clicks. Clicking it is a click on Foxy's own window, which never stops a task. Created once,
//! layered from the start, never restyled; it is only shown and hidden.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use foxy_core::Rect;
use foxy_core::i18n::{Msg, t};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DefWindowProcW, DestroyMenu, DestroyWindow, GetCursorPos, GetSystemMetrics,
    HWND_TOPMOST, IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, MF_SEPARATOR, MF_STRING, PostMessageW,
    SM_CXDRAG, SM_CYDRAG, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NULL, WM_RBUTTONUP,
    WM_SETCURSOR, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::core::PCWSTR;

use crate::assets::{self, Image};
use crate::win::{self, Dib, Monitor};
use crate::{FaceEvent, hit, overlay, ui};

/// While a task runs: how often to check that Foxy's pointer isn't near the fox.
const TIMER_WATCH: usize = 1;
const WATCH_MS: u32 = 100;
/// While he is held or dives into the edge: one frame.
const TIMER_DRAG: usize = 2;
const FRAME_MS: u32 = 15;
/// After the click's hop: open the chat.
const TIMER_OPEN: usize = 3;
const OPEN_AFTER_MS: u32 = 240;
/// How close Foxy's own pointer may come before the fox stops taking clicks (DIP).
const MARGIN_DIP: f64 = 40.0;
/// Sprite pixels at least this opaque take clicks.
const SOLID: u32 = 40;
/// The dive into the edge after a drop.
const DIVE_MS: f64 = 190.0;
/// The swing: how far he leans per px/s of motion, the most he leans, the spring and its damping.
const SWING_PER_SPEED: f32 = 0.0006;
const SWING_MAX: f32 = 0.38;
const SPRING: f32 = 70.0;
const DAMPING: f32 = 9.0;

const CMD_TALK: usize = 1;
const CMD_SETTINGS: usize = 2;
const CMD_HIDE: usize = 3;
const CMD_STOP: usize = 4;
const CMD_QUIT: usize = 5;

/// The dive into the edge after a drop: started, from, to (screen).
type Dive = (Instant, (i32, i32), (i32, i32));

struct Drag {
    sprite: Arc<Image>,
    /// Where he is held, in sprite pixels.
    grab: (f32, f32),
    angle: f32,
    spin: f32,
    /// Pointer speed along x (px/s, smoothed) and the last sample.
    vx: f32,
    last: ((i32, i32), Instant),
    /// After the drop: (started, from, to) of the dive into the edge.
    dive: Option<Dive>,
}

struct Fox {
    hwnd: HWND,
    dib: Option<Dib>,
    shown: bool,
    /// What the hit mask was built for.
    key: Option<(Rect, Rect, assets::PoseFile)>,
    hovered: bool,
    /// Where the left button went down (screen), until it goes up.
    down: Option<(i32, i32)>,
    drag: Option<Drag>,
    watching: bool,
    /// The pointer as the last mouse message put it (screen): the drag follows it.
    pointer: (i32, i32),
}

thread_local! {
    static STATE: RefCell<Option<Fox>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Fox) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn init() -> anyhow::Result<()> {
    let cls = ui::register_class("FoxyFaceFox", Some(fox_proc));
    let hwnd = ui::create(&cls, WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, WS_POPUP)?;
    // Listed only: the capture shield switches it while it is visible, never while hidden.
    win::exclude_from_capture(hwnd);
    STATE.with(|s| {
        *s.borrow_mut() =
            Some(Fox { hwnd, dib: None, shown: false, key: None, hovered: false, down: None, drag: None, watching: false, pointer: (0, 0) })
    });
    Ok(())
}

pub fn destroy() {
    if let Some(hwnd) = with(|f| f.hwnd) {
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// After every animation frame and when a task starts or ends: follow the fox, or step away.
pub fn sync() {
    with(Fox::sync);
}

impl Fox {
    fn sync(&mut self) {
        if self.drag.is_some() {
            return;
        }
        let sitting = overlay::sitting();
        let margin = sitting.as_ref().map_or(0, |s| win::scale(MARGIN_DIP, s.dpi));
        let want = sitting.filter(|s| hit::may_take_clicks(s.clip, margin));
        match want {
            Some(s) => {
                if self.key != Some((s.pose, s.clip, s.file)) && !self.draw_mask(&s) {
                    return self.hide();
                }
                if !self.shown {
                    // SAFETY: our own window; above the lane (both top-most), shown without activation.
                    unsafe {
                        let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
                        let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    }
                    self.shown = true;
                }
            }
            None => self.hide(),
        }
        // During a task Foxy's pointer moves without any animation here: look again every 100 ms.
        let watch = hit::busy() && overlay::sitting().is_some();
        if watch != self.watching {
            self.watching = watch;
            // SAFETY: our own window's timer.
            unsafe {
                if watch {
                    SetTimer(Some(self.hwnd), TIMER_WATCH, WATCH_MS, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), TIMER_WATCH);
                }
            }
        }
    }

    fn hide(&mut self) {
        if self.shown {
            // SAFETY: our own window.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.shown = false;
        }
        if self.hovered {
            self.hovered = false;
            overlay::hover(false);
        }
        self.down = None;
        self.key = None;
    }

    /// The invisible shape of the fox: alpha 1 where his sprite is solid, inside the visible part only.
    fn draw_mask(&mut self, s: &overlay::Sitting) -> bool {
        let Some(sprite) = assets::sprite(s.file, s.orient, s.pose.w, s.pose.h) else { return false };
        let (w, h) = (s.clip.w, s.clip.h);
        if self.dib.as_ref().is_none_or(|d| d.w != w || d.h != h) {
            self.dib = Dib::new(w, h);
        }
        let Some(dib) = self.dib.as_mut() else { return false };
        mask(dib.px(), &sprite, (s.clip.x - s.pose.x, s.clip.y - s.pose.y), (w, h));
        self.key = Some((s.pose, s.clip, s.file));
        dib.present(self.hwnd, s.clip.x, s.clip.y, 255)
    }

    fn start_drag(&mut self, at: (i32, i32)) {
        let Some(s) = overlay::sitting() else { return };
        // Held, he is always the right way up (on the top edge he hangs upside down).
        let upright = if s.orient == assets::Orient::Rot180 { assets::Orient::Normal } else { s.orient };
        let Some(sprite) = assets::sprite(s.file, upright, s.pose.w, s.pose.h) else { return };
        let from = self.down.unwrap_or(at);
        let mut grab = ((from.0 - s.pose.x) as f32, (from.1 - s.pose.y) as f32);
        if upright != s.orient {
            grab = (s.pose.w as f32 - grab.0, s.pose.h as f32 - grab.1);
        }
        self.drag = Some(Drag { sprite, grab, angle: 0.0, spin: 0.0, vx: 0.0, last: (at, Instant::now()), dive: None });
        self.key = None;
        overlay::lift();
        // SAFETY: our own window's timer.
        unsafe { SetTimer(Some(self.hwnd), TIMER_DRAG, FRAME_MS, None) };
        self.frame();
    }

    /// One frame while held or diving: swing toward the lean the motion asks for, then draw.
    fn frame(&mut self) {
        let now = Instant::now();
        let at = self.pointer;
        let Some(d) = self.drag.as_mut() else { return };
        let (pos, alpha) = match d.dive {
            Some((t0, from, to)) => {
                let p = (now.duration_since(t0).as_secs_f64() * 1000.0 / DIVE_MS).min(1.0);
                if p >= 1.0 {
                    return self.end_drag();
                }
                let e = crate::anim::EASE_OUT.ease(p);
                let lerp = |a: i32, b: i32| a + ((b - a) as f64 * e).round() as i32;
                d.angle *= 0.8;
                ((lerp(from.0, to.0), lerp(from.1, to.1)), (255.0 * (1.0 - p * p)) as u8)
            }
            None => {
                let ((lx, _), t) = d.last;
                let dt = now.duration_since(t).as_secs_f32().max(0.001);
                d.vx = 0.75 * d.vx + 0.25 * ((at.0 - lx) as f32 / dt);
                d.last = (at, now);
                let target = (-d.vx * SWING_PER_SPEED).clamp(-SWING_MAX, SWING_MAX);
                let step = dt.min(0.05);
                let acc = -SPRING * (d.angle - target) - DAMPING * d.spin;
                d.spin += acc * step;
                d.angle = (d.angle + d.spin * step).clamp(-0.8, 0.8);
                (at, 255)
            }
        };
        let (angle, grab, sprite) = (d.angle, d.grab, d.sprite.clone());
        let (w, h, ox, oy) = rotated_box(sprite.w, sprite.h, grab, angle);
        if self.dib.as_ref().is_none_or(|b| b.w != w || b.h != h) {
            self.dib = Dib::new(w, h);
        }
        let Some(dib) = self.dib.as_mut() else { return };
        rotate(dib.px(), (w, h), &sprite, grab, (ox, oy), angle);
        dib.present(self.hwnd, pos.0 - ox.round() as i32, pos.1 - oy.round() as i32, alpha);
        if !self.shown {
            // SAFETY: our own window.
            let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
            self.shown = true;
        }
    }

    /// Let go: he dives into the nearest edge of the monitor under the pointer while the lane slides him in.
    fn drop(&mut self) {
        let at = self.pointer;
        let Some(d) = self.drag.as_mut() else { return };
        if d.dive.is_some() {
            return;
        }
        let mon = Monitor::of_point(at.0, at.1);
        let (edge, along) = overlay::nearest_edge(at, &mon.work);
        let wa = mon.work;
        let to = match edge {
            crate::edge::Edge::Right => (wa.x + wa.w, along),
            crate::edge::Edge::Left => (wa.x, along),
            crate::edge::Edge::Bottom => (along, wa.y + wa.h),
            crate::edge::Edge::Top => (along, wa.y),
        };
        d.dive = Some((Instant::now(), at, to));
        overlay::drop_at(edge, along, mon);
    }

    fn end_drag(&mut self) {
        self.drag = None;
        // SAFETY: our own window and timer.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_DRAG);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.shown = false;
        self.key = None;
        self.hovered = false;
        self.down = None;
        // He settles on the edge in a moment; the animation's last frame shows the hit window again.
        ui::wake();
    }
}

/// Pure: the hit mask. `off`: where the visible part starts inside the sprite.
fn mask(px: &mut [u32], sprite: &Image, off: (i32, i32), size: (i32, i32)) {
    let (w, h) = size;
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = (x + off.0, y + off.1);
            let solid = sx >= 0
                && sy >= 0
                && sx < sprite.w
                && sy < sprite.h
                && sprite.px[(sy * sprite.w + sx) as usize] >> 24 >= SOLID;
            px[(y * w + x) as usize] = if solid { 0x0100_0000 } else { 0 };
        }
    }
}

/// Pure: the box a `w`×`h` sprite turned by `angle` about `pivot` needs, and where the pivot lands in it.
fn rotated_box(w: i32, h: i32, pivot: (f32, f32), angle: f32) -> (i32, i32, f32, f32) {
    let (s, c) = angle.sin_cos();
    let corners = [(0.0, 0.0), (w as f32, 0.0), (0.0, h as f32), (w as f32, h as f32)];
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (x, y) in corners {
        let (dx, dy) = (x - pivot.0, y - pivot.1);
        let (rx, ry) = (dx * c - dy * s, dx * s + dy * c);
        (x0, y0, x1, y1) = (x0.min(rx), y0.min(ry), x1.max(rx), y1.max(ry));
    }
    (((x1 - x0).ceil() as i32 + 2).max(1), ((y1 - y0).ceil() as i32 + 2).max(1), -x0 + 1.0, -y0 + 1.0)
}

/// Pure: draw `sprite` turned by `angle` about its `pivot`, which lands at `at` in the buffer (bilinear,
/// premultiplied).
fn rotate(px: &mut [u32], size: (i32, i32), sprite: &Image, pivot: (f32, f32), at: (f32, f32), angle: f32) {
    let (w, h) = size;
    let (s, c) = angle.sin_cos();
    let get = |x: i32, y: i32| -> [f32; 4] {
        if x < 0 || y < 0 || x >= sprite.w || y >= sprite.h {
            return [0.0; 4];
        }
        let p = sprite.px[(y * sprite.w + x) as usize];
        [(p >> 24) as f32, ((p >> 16) & 255) as f32, ((p >> 8) & 255) as f32, (p & 255) as f32]
    };
    for y in 0..h {
        for x in 0..w {
            // Back from the buffer into the sprite: turn by -angle about the pivot.
            let (dx, dy) = (x as f32 + 0.5 - at.0, y as f32 + 0.5 - at.1);
            let (sx, sy) = (dx * c + dy * s + pivot.0 - 0.5, -dx * s + dy * c + pivot.1 - 0.5);
            let (fx, fy) = (sx.floor(), sy.floor());
            let (tx, ty) = (sx - fx, sy - fy);
            let (ix, iy) = (fx as i32, fy as i32);
            let (a, b, cc, d) = (get(ix, iy), get(ix + 1, iy), get(ix, iy + 1), get(ix + 1, iy + 1));
            let mut out = 0u32;
            for k in 0..4 {
                let v = (a[k] * (1.0 - tx) + b[k] * tx) * (1.0 - ty) + (cc[k] * (1.0 - tx) + d[k] * tx) * ty;
                out |= (v.round().clamp(0.0, 255.0) as u32) << (24 - 8 * k);
            }
            px[(y * w + x) as usize] = out;
        }
    }
}

fn menu(hwnd: HWND) {
    let busy = hit::busy();
    // SAFETY: a short-lived menu owned here; TrackPopupMenu needs our window in front, and the WM_NULL after it
    // is the documented fix for menus that do not close.
    let cmd = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let items = [(CMD_TALK, t(Msg::FoxTalk)), (CMD_SETTINGS, t(Msg::TraySettings)), (CMD_HIDE, t(Msg::FoxHideHour))];
        let wide: Vec<(usize, Vec<u16>)> = items.iter().map(|&(id, s)| (id, win::wide(s))).collect();
        for (id, w) in &wide {
            let _ = AppendMenuW(m, MF_STRING, *id, PCWSTR(w.as_ptr()));
        }
        let stop = win::wide(t(Msg::Stop));
        if busy {
            let _ = AppendMenuW(m, MF_STRING, CMD_STOP, PCWSTR(stop.as_ptr()));
        }
        let quit = win::wide(t(Msg::TrayQuit));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, CMD_QUIT, PCWSTR(quit.as_ptr()));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        cmd.0 as usize
    };
    match cmd {
        CMD_TALK => ui::emit(FaceEvent::VoiceStart { hands_free: true }),
        CMD_SETTINGS => ui::emit(FaceEvent::OpenSettings),
        CMD_HIDE => {
            overlay::snooze(Instant::now() + Duration::from_secs(3600));
            crate::bubble::say("");
        }
        CMD_STOP => ui::emit(FaceEvent::StopRequested),
        CMD_QUIT => ui::quit(),
        _ => {}
    }
}

/// A mouse message's point, on the screen (the message's own point, not where the mouse is now).
fn screen_point(hwnd: HWND, lp: LPARAM) -> (i32, i32) {
    let mut p = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
    // SAFETY: valid in/out pointer, our own window.
    let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p) };
    (p.x, p.y)
}

fn moved_far(a: (i32, i32), b: (i32, i32)) -> bool {
    // SAFETY: plain metric queries.
    let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG).max(4), GetSystemMetrics(SM_CYDRAG).max(4)) };
    (a.0 - b.0).abs() > dx || (a.1 - b.1).abs() > dy
}

unsafe extern "system" fn fox_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            // SAFETY: a system cursor.
            unsafe {
                if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let at = screen_point(hwnd, lp);
            let start = with(|f| {
                f.pointer = at;
                if !f.hovered && f.drag.is_none() {
                    f.hovered = true;
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    // SAFETY: valid struct for our own window.
                    let _ = unsafe { TrackMouseEvent(&mut tme) };
                    overlay::hover(true);
                }
                f.drag.is_none() && f.down.is_some_and(|d| moved_far(d, at))
            })
            .unwrap_or(false);
            if start {
                with(|f| f.start_drag(at));
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|f| {
                if f.drag.is_none() && f.hovered {
                    f.hovered = false;
                    overlay::hover(false);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let at = screen_point(hwnd, lp);
            with(|f| {
                f.down = Some(at);
                f.pointer = at;
            });
            // SAFETY: our own window.
            unsafe { SetCapture(hwnd) };
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (dragging, clicked) = with(|f| (f.drag.is_some(), f.down.take().is_some())).unwrap_or((false, false));
            if dragging {
                with(Fox::drop);
            }
            // SAFETY: we hold the capture.
            let _ = unsafe { ReleaseCapture() };
            if !dragging && clicked {
                overlay::hop();
                // SAFETY: our own window's timer.
                unsafe { SetTimer(Some(hwnd), TIMER_OPEN, OPEN_AFTER_MS, None) };
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Lost the pointer mid-drag (another window took the capture): drop him where he is.
            with(Fox::drop);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            menu(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_WATCH => sync(),
                TIMER_DRAG => {
                    with(Fox::frame);
                }
                TIMER_OPEN => {
                    // SAFETY: our own timer.
                    let _ = unsafe { KillTimer(Some(hwnd), TIMER_OPEN) };
                    crate::popup::show_card();
                }
                _ => {}
            }
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sprite() -> Image {
        // 4×2: the left half solid, a faint pixel, the rest empty.
        let mut px = vec![0u32; 8];
        for i in [0, 1, 4, 5] {
            px[i] = 0xFF80_4020;
        }
        px[2] = 0x1000_0000;
        Image { w: 4, h: 2, px }
    }

    #[test]
    fn only_the_fox_himself_takes_clicks() {
        let s = sprite();
        let mut px = vec![9u32; 8];
        mask(&mut px, &s, (0, 0), (4, 2));
        assert_eq!(px, [0x0100_0000, 0x0100_0000, 0, 0, 0x0100_0000, 0x0100_0000, 0, 0], "solid pixels only, at alpha 1");
        // Only the part on screen: a clip that starts one pixel in.
        let mut px = vec![9u32; 3];
        mask(&mut px, &s, (1, 1), (3, 1));
        assert_eq!(px, [0x0100_0000, 0, 0]);
    }

    #[test]
    fn a_held_fox_turns_about_where_he_is_held() {
        let (w, h, ox, oy) = rotated_box(100, 50, (50.0, 0.0), 0.0);
        assert_eq!((w, h), (102, 52));
        assert_eq!((ox, oy), (51.0, 1.0));
        let (w, h, _, _) = rotated_box(100, 50, (50.0, 0.0), std::f32::consts::FRAC_PI_2);
        assert!((w - 52).abs() <= 1 && (h - 102).abs() <= 1, "{w}×{h}");
        // Unturned, the sprite comes out as it was.
        let s = sprite();
        let (w, h, ox, oy) = rotated_box(4, 2, (0.0, 0.0), 0.0);
        let mut px = vec![0u32; (w * h) as usize];
        rotate(&mut px, (w, h), &s, (0.0, 0.0), (ox, oy), 0.0);
        let at = |x: i32, y: i32| px[((y + oy as i32) * w + x + ox as i32) as usize];
        assert_eq!((at(0, 0), at(1, 1), at(3, 0)), (0xFF80_4020, 0xFF80_4020, 0));
    }
}
