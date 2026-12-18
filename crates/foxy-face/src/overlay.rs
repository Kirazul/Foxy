//! Foxy's lane: one click-through layered window glued to an edge of the work area. The sprite slides inside
//! it, so the window clips him exactly like the screen edge does ("never fully visible").
//!
//! Motions are queued steps (build, slide, wait, glide, bye, remove) driven by the UI animation timer;
//! nothing runs while he sits still.
//!
//! Two presenters: DirectComposition ([`comp`], the default), where each step hands its whole motion to the
//! compositor once, and GDI (the fallback), where every timer tick draws a frame into a DIB for
//! `UpdateLayeredWindow`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Instant;

use foxy_core::{Pose, Rect};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SetWindowPos, ShowWindow, WM_MOUSEACTIVATE, WM_NCHITTEST, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::anim::{self, Track};
use crate::assets::{self, Orient};
use crate::comp::{self, CompLane, Motion};
use crate::edge::{self, Edge, Tuning};
use crate::win::{self, Dib, Monitor};
use crate::{gfx, ui};

/// Where Foxy sits, for placing the bubble and the approval card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub edge: Edge,
    /// The lane window (screen pixels).
    pub lane: Rect,
    /// The visible pose inside the lane when fully in (screen pixels).
    pub pose: Rect,
    pub work: Rect,
    pub dpi: u32,
}

struct Lane {
    edge: Edge,
    mon: Monitor,
    scale: f64,
    size: (i32, i32),
    along: i32,
    /// Current window rect (moves during a glide).
    rect: Rect,
    /// 1 = behind the edge, 0 = fully in, negative = leaning in.
    hidden: f64,
}

enum Step {
    Build { edge: Edge, along: i32, mon: Monitor },
    Slide(Track),
    Wait(f64),
    Glide { along: i32 },
    Bye,
    Remove,
}

enum Running {
    Slide(Track),
    Wait(f64),
    Glide { from: Rect, to: Rect, track: Track },
}

struct Overlay {
    hwnd: HWND,
    /// The GDI presenter's frame buffer.
    dib: Option<Dib>,
    /// The DirectComposition presenter (None = GDI).
    comp: Option<CompLane>,
    /// The fox offset last held still by the compositor, so ticks without change commit nothing.
    comp_still: Option<(f32, f32)>,
    lane: Option<Lane>,
    /// The mood the app asked for.
    pose: Pose,
    /// The mood drawn (bye while leaving).
    shown: Pose,
    leaving: bool,
    /// Previous pose fading out.
    fade: Option<(Pose, Instant)>,
    queue: VecDeque<Step>,
    running: Option<(Running, Instant)>,
    /// Where the lane will be once the queue has played: (edge, along, monitor).
    planned: Option<(Edge, i32, Monitor)>,
    /// The app wants Foxy on screen (Enter until Leave).
    wanted: bool,
    last_target: Option<Rect>,
    published: Option<Anchor>,
    visible: bool,
    /// The user holds him (dragging): the lane is gone until he is dropped.
    held: bool,
    /// The user put him somewhere this time: he stays there instead of following the work, until he leaves.
    pinned: bool,
    /// The pointer rests on him: he looks at it (Curious), whatever the app's pose.
    hovered: bool,
    /// "Hide for 1 hour": he doesn't come out until then.
    snoozed_until: Option<Instant>,
}

/// Where the user put the fox last time (HKCU state "FoxPlace"): edge, share along it, a point on that monitor.
const PLACE_KEY: &str = "FoxPlace";

thread_local! {
    static STATE: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Overlay) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn init() -> anyhow::Result<()> {
    let cls = ui::register_class("FoxyFaceLane", Some(lane_proc));
    let comp = CompLane::create(&cls);
    let hwnd = match &comp {
        Some(c) => c.hwnd(),
        None => ui::create(
            &cls,
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            WS_POPUP,
        )?,
    };
    win::exclude_from_capture(hwnd);
    win::dwm_plain(hwnd);
    STATE.with(|s| {
        *s.borrow_mut() = Some(Overlay {
            hwnd,
            dib: None,
            comp,
            comp_still: None,
            lane: None,
            pose: Pose::Peek,
            shown: Pose::Peek,
            leaving: false,
            fade: None,
            queue: VecDeque::new(),
            running: None,
            planned: None,
            wanted: false,
            last_target: None,
            published: None,
            visible: false,
            held: false,
            pinned: false,
            hovered: false,
            snoozed_until: None,
        })
    });
    Ok(())
}

pub fn destroy() {
    // The composition presenter destroys its own window.
    if let Some(hwnd) = with(|o| o.comp.is_none().then_some(o.hwnd)).flatten() {
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    STATE.with(|s| s.try_borrow_mut().map(|mut s| *s = None).ok());
}

/// Foxy appears near `target`, or on the right edge at 45% height of the foreground window's monitor.
pub fn enter(target: Option<Rect>) {
    with(|o| {
        o.wanted = true;
        if target.is_some() {
            o.last_target = target;
        }
        if win::user_is_busy() || o.snoozed() || o.held {
            return;
        }
        match target.or(o.last_target) {
            _ if o.pinned && o.planned.is_some() => {}
            None if o.planned.is_none() && saved_place().is_some() => {
                if let Some((edge, along, mon)) = saved_place() {
                    o.queue_enter(edge, along, mon);
                }
            }
            Some(t) => o.plan_target(t),
            None if o.planned.is_none() => {
                let mon = Monitor::of_rect(&foreground_rect());
                let along = mon.work.y + (mon.work.h as f64 * 0.45).round() as i32;
                o.queue_enter(Edge::Right, along, mon);
            }
            None => {}
        }
    });
    ui::wake();
}

/// The work moved: glide along the edge or switch edges.
pub fn target(r: Rect) {
    with(|o| {
        o.last_target = Some(r);
        if o.wanted && !o.pinned && !o.held && !o.snoozed() && !(o.planned.is_none() && win::user_is_busy()) {
            o.plan_target(r);
        }
    });
    ui::wake();
}

/// Bye pose, anticipation, slide out.
pub fn leave() {
    with(|o| {
        o.wanted = false;
        o.pinned = false;
        o.queue.clear();
        if o.lane.is_some() || o.running.is_some() {
            o.queue_leave();
        }
        o.planned = None;
    });
    ui::wake();
}

/// Change mood with a crossfade.
pub fn pose(p: Pose) {
    with(|o| {
        o.pose = p;
        if !o.leaving && !o.hovered {
            o.set_shown(p);
        }
    });
    ui::wake();
}

/// The fox as he sits on screen, for his hit window: the pose's screen rect, the part of it on screen (inside the
/// work area), and the sprite that is drawn there. None while he enters, glides, leaves, is held or away.
pub struct Sitting {
    pub pose: Rect,
    pub clip: Rect,
    pub file: assets::PoseFile,
    pub orient: Orient,
    pub dpi: u32,
}

pub fn sitting() -> Option<Sitting> {
    with(|o| {
        let l = o.lane.as_ref()?;
        let gliding = matches!(o.running, Some((Running::Glide { .. }, _)))
            || o.queue.iter().any(|s| matches!(s, Step::Glide { .. } | Step::Bye | Step::Remove | Step::Build { .. }));
        if o.leaving || o.held || gliding || l.hidden > 0.2 {
            return None;
        }
        let a = o.anchor_for(l.edge, l.mon, l.scale, l.size, l.rect);
        let clip = intersect(&a.pose, &l.mon.work)?;
        Some(Sitting { pose: a.pose, clip, file: l.edge.file(o.shown), orient: orient(l.edge), dpi: l.mon.dpi })
    })
    .flatten()
}

fn intersect(a: &Rect, b: &Rect) -> Option<Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// The pointer came to rest on him, or left: he looks at it (Curious), then back to what he was doing.
pub fn hover(on: bool) {
    with(|o| {
        if o.hovered == on || o.leaving {
            return;
        }
        o.hovered = on;
        o.set_shown(if on { Pose::Curious } else { o.pose });
    });
    ui::wake();
}

/// Clicked: a happy little duck-and-pop.
pub fn hop() {
    with(|o| {
        if o.lane.is_none() || o.leaving {
            return;
        }
        o.set_shown(Pose::Happy);
        o.queue.push_back(Step::Slide(anim::hop()));
    });
    ui::wake();
}

/// Picked up: the lane goes (the hit window draws him under the pointer until he is dropped).
pub fn lift() {
    with(|o| {
        o.held = true;
        o.hovered = false;
        o.queue.clear();
        o.running = None;
        o.lane = None;
        o.fade = None;
        o.planned = None;
        o.hide_window();
    });
    ui::wake();
}

/// Dropped: he slides into `edge` of `mon` at `along` and snaps there, stays for this time, and it is saved as
/// his place. If the app no longer wants him on screen, he goes again after a moment.
pub fn drop_at(edge: Edge, along: i32, mon: Monitor) {
    with(|o| {
        o.held = false;
        o.pinned = true;
        o.queue.clear();
        o.queue.push_back(Step::Build { edge, along, mon });
        o.queue.push_back(Step::Slide(anim::snap_in()));
        o.planned = Some((edge, along, mon));
        if !o.wanted {
            o.queue.push_back(Step::Wait(1200.0));
            o.queue_leave();
            o.planned = None;
        }
    });
    save_place(edge, along, &mon);
    ui::wake();
}

/// "Hide for 1 hour": he leaves now and doesn't come out until `until`.
pub fn snooze(until: Instant) {
    with(|o| {
        o.snoozed_until = Some(until);
        o.hovered = false;
        o.queue.clear();
        if o.lane.is_some() || o.running.is_some() {
            o.queue_leave();
        }
        o.planned = None;
    });
    ui::wake();
}

fn save_place(edge: Edge, along: i32, mon: &Monitor) {
    win::state_set(PLACE_KEY, &place_text(edge, along, &mon.work));
}

fn saved_place() -> Option<(Edge, i32, Monitor)> {
    let text = win::state_get(PLACE_KEY)?;
    let (edge, share, (x, y)) = parse_place(&text)?;
    let mon = Monitor::of_point(x, y);
    Some((edge, along_at(edge, share, &mon.work), mon))
}

/// Pure: "right,0.4500,2560,700": the edge, the share along it, and the work area's centre (finds the monitor).
fn place_text(edge: Edge, along: i32, wa: &Rect) -> String {
    let share = if edge.is_side() { (along - wa.y) as f64 / wa.h.max(1) as f64 } else { (along - wa.x) as f64 / wa.w.max(1) as f64 };
    let name = match edge {
        Edge::Right => "right",
        Edge::Left => "left",
        Edge::Bottom => "bottom",
        Edge::Top => "top",
    };
    let (cx, cy) = wa.center();
    format!("{name},{:.4},{cx},{cy}", share.clamp(0.0, 1.0))
}

fn parse_place(text: &str) -> Option<(Edge, f64, (i32, i32))> {
    let mut it = text.split(',').map(str::trim);
    let edge = match it.next()? {
        "right" => Edge::Right,
        "left" => Edge::Left,
        "bottom" => Edge::Bottom,
        "top" => Edge::Top,
        _ => return None,
    };
    let share: f64 = it.next()?.parse().ok().filter(|v: &f64| v.is_finite())?;
    let (x, y) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    Some((edge, share.clamp(0.0, 1.0), (x, y)))
}

fn along_at(edge: Edge, share: f64, wa: &Rect) -> i32 {
    if edge.is_side() { wa.y + (wa.h as f64 * share).round() as i32 } else { wa.x + (wa.w as f64 * share).round() as i32 }
}

/// Pure: the edge of `wa` nearest to the point, and where along it (a drop snaps there).
pub fn nearest_edge(p: (i32, i32), wa: &Rect) -> (Edge, i32) {
    let (x, y) = (p.0.clamp(wa.x, wa.x + wa.w), p.1.clamp(wa.y, wa.y + wa.h));
    let d = [(Edge::Left, x - wa.x), (Edge::Right, wa.x + wa.w - x), (Edge::Top, y - wa.y), (Edge::Bottom, wa.y + wa.h - y)];
    let (edge, _) = d.into_iter().min_by_key(|&(_, d)| d).unwrap_or((Edge::Right, 0));
    (edge, if edge.is_side() { y } else { x })
}

/// Advance animations. Returns true while anything still moves.
pub fn tick(now: Instant) -> bool {
    with(|o| o.tick(now)).unwrap_or(false)
}

/// The anchor if it changed since the last call (Some(None) = Foxy is moving or gone).
pub fn take_anchor_change() -> Option<Option<Anchor>> {
    with(|o| {
        let a = o.settled_anchor();
        if a != o.published {
            o.published = a;
            Some(a)
        } else {
            None
        }
    })
    .flatten()
}

/// Where Foxy is or is about to be, even mid-animation (for placing the approval card).
pub fn anchor_hint() -> Option<Anchor> {
    with(|o| {
        if let Some(l) = &o.lane {
            return Some(o.anchor_for(l.edge, l.mon, l.scale, l.size, l.rect));
        }
        let (edge, along, mon) = o.planned?;
        let scale = edge::art_scale(&mon.work);
        let size = edge::lane_size(edge, scale);
        let rect = edge::lane_rect(edge, along, &mon.work, size, Tuning::for_dpi(mon.dpi).margin);
        Some(o.anchor_for(edge, mon, scale, size, rect))
    })
    .flatten()
}

/// Monitors or the taskbar changed: re-fit the lane to its monitor's new work area.
pub fn refresh_geometry() {
    with(|o| {
        let Some(l) = o.lane.as_mut() else { return };
        let mon = Monitor::of_rect(&l.rect);
        l.mon = mon;
        l.scale = edge::art_scale(&mon.work);
        l.size = edge::lane_size(l.edge, l.scale);
        l.rect = edge::lane_rect(l.edge, l.along, &mon.work, l.size, Tuning::for_dpi(mon.dpi).margin);
        o.planned = o.planned.map(|(e, a, _)| (e, a, mon));
        o.dib = None;
        o.comp_place();
        o.render();
    });
}

fn foreground_rect() -> Rect {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    // SAFETY: r is a valid out-pointer; a failure leaves the cursor position as the fallback.
    if unsafe { GetWindowRect(win::foreground(), &mut r) }.is_ok() && r.right > r.left {
        return win::to_rect(&r);
    }
    let (x, y) = win::cursor_pos();
    Rect::new(x, y, 1, 1)
}

impl Overlay {
    fn snoozed(&mut self) -> bool {
        match self.snoozed_until {
            Some(t) if Instant::now() < t => true,
            Some(_) => {
                self.snoozed_until = None;
                false
            }
            None => false,
        }
    }

    fn queue_enter(&mut self, edge: Edge, along: i32, mon: Monitor) {
        self.queue.push_back(Step::Build { edge, along, mon });
        self.queue.push_back(Step::Slide(anim::enter_peek()));
        self.queue.push_back(Step::Wait(anim::ENTER_PAUSE_MS));
        self.queue.push_back(Step::Slide(anim::enter_in()));
        self.planned = Some((edge, along, mon));
    }

    fn queue_leave(&mut self) {
        self.queue.push_back(Step::Bye);
        self.queue.push_back(Step::Slide(anim::exit()));
        self.queue.push_back(Step::Remove);
    }

    fn plan_target(&mut self, t: Rect) {
        let mon = Monitor::of_rect(&t);
        let tune = Tuning::for_dpi(mon.dpi);
        let scale = edge::art_scale(&mon.work);
        let current = match self.planned {
            Some((e, _, m)) if m.handle == mon.handle => Some(e),
            _ => None,
        };
        let (edge, along) = edge::choose_edge(&t, &mon.work, |e| edge::lane_size(e, scale), current, tune);
        match self.planned {
            Some((e, a, m)) if m.handle == mon.handle && e == edge => {
                let size = edge::lane_size(edge, scale);
                let from = edge::lane_rect(edge, a, &mon.work, size, tune.margin);
                let to = edge::lane_rect(edge, along, &mon.work, size, tune.margin);
                if (from.x - to.x).abs() + (from.y - to.y).abs() > win::scale(30.0, mon.dpi) {
                    // Collapse rapid moves into one glide.
                    if let Some(Step::Glide { along: queued }) = self.queue.back_mut() {
                        *queued = along;
                    } else {
                        self.queue.push_back(Step::Glide { along });
                    }
                    self.planned = Some((e, along, m));
                }
            }
            Some(_) => {
                self.queue.clear();
                if self.lane.is_some() || self.running.is_some() {
                    self.queue_leave();
                }
                self.queue_enter(edge, along, mon);
            }
            None => self.queue_enter(edge, along, mon),
        }
    }

    fn set_shown(&mut self, p: Pose) {
        if let Some(l) = &self.lane
            && l.edge.file(p) != l.edge.file(self.shown)
            && l.hidden < 0.999
        {
            self.fade = Some((self.shown, Instant::now()));
        }
        self.shown = p;
        self.comp_pose(if self.fade.is_some() { anim::CROSSFADE_MS } else { 0.0 });
    }

    /// Composition: cover the lane's edge strip and show the current pose (after a new lane or new geometry).
    fn comp_place(&mut self) {
        let (Some(c), Some(l)) = (self.comp.as_mut(), self.lane.as_ref()) else { return };
        c.place(comp::strip_rect(l.edge, &l.mon.work, l.size));
        self.comp_still = None;
        self.visible = true;
        self.comp_pose(0.0);
    }

    /// Composition: show the current pose, crossfading over `fade_ms` (0 = at once).
    fn comp_pose(&mut self, fade_ms: f64) {
        let (Some(c), Some(l)) = (self.comp.as_mut(), self.lane.as_ref()) else { return };
        let file = l.edge.file(self.shown);
        let (pw, ph) = edge::pose_box(file, l.scale);
        let Some(sprite) = assets::sprite(file, orient(l.edge), pw, ph) else { return };
        c.set_pose(file, &sprite, edge::fit(l.edge, l.size, (pw, ph)), fade_ms);
    }

    /// Composition: hand the slide or glide that starts now to the compositor, which plays it on its own clock.
    fn comp_play(&mut self) {
        let (Some(c), Some(l), Some((run, _))) = (self.comp.as_mut(), self.lane.as_ref(), self.running.as_ref()) else {
            return;
        };
        let spot = spotter(l, c.strip());
        let (x, y, hidden) = (l.rect.x as f64, l.rect.y as f64, l.hidden);
        match run {
            Running::Slide(track) => {
                // Only the axis across the edge moves.
                let at = |ms: f64| spot(x, y, track.sample(ms).0);
                let (sx, sy) = at(0.0);
                if l.edge.is_side() {
                    c.set_offset(Motion::Over(track.ms, &|ms| at(ms).0), Motion::At(sy as f32));
                } else {
                    c.set_offset(Motion::At(sx as f32), Motion::Over(track.ms, &|ms| at(ms).1));
                }
            }
            Running::Glide { from, to, track } => {
                let at = |ms: f64| {
                    let p = track.sample(ms).0;
                    let lerp = |a: i32, b: i32| a as f64 + (b - a) as f64 * p;
                    spot(lerp(from.x, to.x), lerp(from.y, to.y), hidden)
                };
                let (sx, sy) = at(0.0);
                if l.edge.is_side() {
                    c.set_offset(Motion::At(sx as f32), Motion::Over(track.ms, &|ms| at(ms).1));
                } else {
                    c.set_offset(Motion::Over(track.ms, &|ms| at(ms).0), Motion::At(sy as f32));
                }
            }
            Running::Wait(_) => return,
        }
        self.comp_still = None;
    }

    /// Composition: hold the fox where the state says he is (nothing to do while the compositor plays a motion).
    fn comp_render(&mut self) {
        let Some(c) = self.comp.as_mut() else { return };
        let Some(l) = self.lane.as_ref() else {
            if self.visible {
                c.hide();
                self.visible = false;
            }
            return;
        };
        if matches!(self.running, Some((Running::Slide(_) | Running::Glide { .. }, _))) {
            return;
        }
        let (x, y) = spotter(l, c.strip())(l.rect.x as f64, l.rect.y as f64, l.hidden);
        let still = (x as f32, y as f32);
        if self.comp_still != Some(still) {
            c.set_offset(Motion::At(still.0), Motion::At(still.1));
            self.comp_still = Some(still);
        }
        self.visible = true;
    }

    fn start(&mut self, step: Step, now: Instant) {
        match step {
            Step::Build { edge, along, mon } => {
                let scale = edge::art_scale(&mon.work);
                let size = edge::lane_size(edge, scale);
                let rect = edge::lane_rect(edge, along, &mon.work, size, Tuning::for_dpi(mon.dpi).margin);
                self.lane = Some(Lane { edge, mon, scale, size, along, rect, hidden: 1.0 });
                self.leaving = false;
                self.fade = None;
                self.shown = self.pose;
                self.dib = None;
                prepare_sprites(edge, scale);
                if self.comp.is_some() {
                    self.comp_place();
                } else {
                    // Re-assert top-most: other top-most windows may have come up since.
                    // SAFETY: our own window.
                    let _ = unsafe {
                        SetWindowPos(self.hwnd, Some(HWND_TOPMOST), rect.x, rect.y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE)
                    };
                }
            }
            Step::Slide(mut track) => {
                if let Some(l) = &self.lane {
                    track.keys[0].1 = l.hidden;
                    self.running = Some((Running::Slide(track), now));
                    self.comp_play();
                }
            }
            Step::Wait(ms) => self.running = Some((Running::Wait(ms), now)),
            Step::Glide { along } => {
                if let Some(l) = self.lane.as_mut() {
                    let to = edge::lane_rect(l.edge, along, &l.mon.work, l.size, Tuning::for_dpi(l.mon.dpi).margin);
                    l.along = along;
                    self.running = Some((Running::Glide { from: l.rect, to, track: anim::glide() }, now));
                    self.comp_play();
                }
            }
            Step::Bye => {
                let visible = self.lane.as_ref().is_some_and(|l| l.hidden < 0.99);
                if visible {
                    self.set_shown(Pose::Bye);
                    self.leaving = true;
                    self.running = Some((Running::Wait(anim::BYE_HOLD_MS), now));
                }
            }
            Step::Remove => {
                self.lane = None;
                self.fade = None;
                self.leaving = false;
                self.shown = self.pose;
                self.dib = None;
                self.hide_window();
            }
        }
    }

    fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        loop {
            if self.running.is_none() {
                let Some(step) = self.queue.pop_front() else { break };
                self.start(step, now);
                changed = true;
                continue;
            }
            let Some((run, started)) = self.running.as_ref() else { break };
            let ms = now.saturating_duration_since(*started).as_secs_f64() * 1000.0;
            let done = match run {
                Running::Slide(track) => {
                    let (v, done) = track.sample(ms);
                    if let Some(l) = self.lane.as_mut() {
                        l.hidden = v;
                    }
                    changed = true;
                    done
                }
                Running::Wait(len) => ms >= *len,
                Running::Glide { from, to, track } => {
                    let (p, done) = track.sample(ms);
                    let lerp = |a: i32, b: i32| a + ((b - a) as f64 * p).round() as i32;
                    let r = Rect::new(lerp(from.x, to.x), lerp(from.y, to.y), from.w, from.h);
                    if let Some(l) = self.lane.as_mut() {
                        l.rect = r;
                    }
                    changed = true;
                    done
                }
            };
            if done {
                self.running = None;
            } else {
                break;
            }
        }
        if let Some((_, t0)) = self.fade {
            changed = true;
            if now.saturating_duration_since(t0).as_secs_f64() * 1000.0 >= anim::CROSSFADE_MS {
                self.fade = None;
            }
        }
        if changed {
            self.render();
        }
        self.running.is_some() || !self.queue.is_empty() || self.fade.is_some()
    }

    fn anchor_for(&self, edge: Edge, mon: Monitor, scale: f64, size: (i32, i32), rect: Rect) -> Anchor {
        let (pw, ph) = edge::pose_box(edge.file(self.shown), scale);
        let (fx, fy) = edge::fit(edge, size, (pw, ph));
        Anchor { edge, lane: rect, pose: Rect::new(rect.x + fx, rect.y + fy, pw, ph), work: mon.work, dpi: mon.dpi }
    }

    /// The anchor while Foxy sits still and fully in; None while he moves or is away.
    fn settled_anchor(&self) -> Option<Anchor> {
        let l = self.lane.as_ref()?;
        if self.running.is_some() || !self.queue.is_empty() || l.hidden.abs() > 0.02 || self.leaving {
            return None;
        }
        Some(self.anchor_for(l.edge, l.mon, l.scale, l.size, l.rect))
    }

    fn hide_window(&mut self) {
        if let Some(c) = self.comp.as_mut() {
            if self.visible {
                c.hide();
                self.visible = false;
            }
            return;
        }
        if self.visible {
            // SAFETY: our own window.
            unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
            self.visible = false;
        }
    }

    fn render(&mut self) {
        if self.comp.is_some() {
            return self.comp_render();
        }
        let started = Instant::now();
        let Some(l) = self.lane.as_ref() else {
            self.hide_window();
            return;
        };
        if l.hidden >= 0.999 {
            self.hide_window();
            return;
        }
        let (w, h) = l.size;
        if self.dib.as_ref().is_none_or(|d| d.w != w || d.h != h) {
            self.dib = Dib::new(w, h);
        }
        let Some(dib) = self.dib.as_mut() else { return };
        let (edge, scale, rect) = (l.edge, l.scale, l.rect);
        let (ox, oy) = edge.hidden_offset(l.hidden, w, h);
        let px = dib.px();
        px.fill(0);
        let fade_t = self
            .fade
            .map(|(_, t0)| (t0.elapsed().as_secs_f64() * 1000.0 / anim::CROSSFADE_MS).clamp(0.0, 1.0))
            .unwrap_or(1.0);
        if let Some((prev, _)) = self.fade {
            draw_pose(px, edge, prev, (w, h), scale, (ox, oy), ((1.0 - fade_t) * 256.0) as u32);
        }
        draw_pose(px, edge, self.shown, (w, h), scale, (ox, oy), (fade_t * 256.0) as u32);
        dib.present(self.hwnd, rect.x, rect.y, 255);
        crate::perf::frame("lane", started);
        if !self.visible {
            // SAFETY: our own window; shown without activation, after its first frame is in place.
            unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
            self.visible = true;
        }
    }
}

/// Composition: maps a lane top-left (screen) and a hidden fraction to the fox's top-left inside `strip`.
fn spotter(l: &Lane, strip: Rect) -> impl Fn(f64, f64, f64) -> (f64, f64) + use<> {
    let (edge, (w, h)) = (l.edge, l.size);
    move |x, y, hidden| {
        let (dx, dy) = edge.hidden_offset_f(hidden, w, h);
        (x - strip.x as f64 + dx, y - strip.y as f64 + dy)
    }
}

fn orient(edge: Edge) -> Orient {
    match edge {
        Edge::Right | Edge::Bottom => Orient::Normal,
        Edge::Left => Orient::Mirror,
        Edge::Top => Orient::Rot180,
    }
}

fn draw_pose(px: &mut [u32], edge: Edge, pose: Pose, lane: (i32, i32), scale: f64, off: (i32, i32), k: u32) {
    let file = edge.file(pose);
    let (pw, ph) = edge::pose_box(file, scale);
    let Some(sprite) = assets::sprite(file, orient(edge), pw, ph) else { return };
    let (fx, fy) = edge::fit(edge, lane, (pw, ph));
    gfx::blit(px, lane.0, lane.1, &sprite, fx + off.0, fy + off.1, k.min(256));
}

/// Scale every pose of this edge in the background so pose changes never stall a frame.
fn prepare_sprites(edge: Edge, scale: f64) {
    let poses =
        [Pose::Peek, Pose::Curious, Pose::Think, Pose::Type, Pose::Ask, Pose::Happy, Pose::Puzzled, Pose::Shh, Pose::Bye];
    let mut jobs: Vec<_> = poses
        .iter()
        .map(|&p| {
            let f = edge.file(p);
            let (w, h) = edge::pose_box(f, scale);
            (f, orient(edge), w, h)
        })
        .collect();
    jobs.dedup();
    assets::prepare(jobs);
}

unsafe extern "system" fn lane_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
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
    fn a_dropped_fox_snaps_to_the_nearest_edge() {
        let wa = Rect::new(0, 0, 1920, 1040);
        assert_eq!(nearest_edge((1900, 500), &wa), (Edge::Right, 500));
        assert_eq!(nearest_edge((10, 300), &wa), (Edge::Left, 300));
        assert_eq!(nearest_edge((900, 1030), &wa), (Edge::Bottom, 900));
        assert_eq!(nearest_edge((900, 5), &wa), (Edge::Top, 900));
        assert_eq!(nearest_edge((5000, -50), &wa).0, Edge::Right, "outside: clamped first");
        let second = Rect::new(1920, 0, 2560, 1400);
        assert_eq!(nearest_edge((1930, 700), &second), (Edge::Left, 700), "any monitor");
    }

    #[test]
    fn the_place_survives_a_restart() {
        let wa = Rect::new(1920, 0, 2560, 1400);
        let text = place_text(Edge::Left, 350, &wa);
        let (edge, share, at) = parse_place(&text).unwrap();
        assert_eq!((edge, at), (Edge::Left, wa.center()));
        assert_eq!(along_at(edge, share, &wa), 350);
        assert_eq!(parse_place("middle,0.5,1,1"), None);
        assert_eq!(parse_place("top,NaN,1,1"), None);
        assert_eq!(parse_place("top,7,1,1").map(|p| p.1), Some(1.0), "clamped");
    }

    #[test]
    fn rects_intersect_or_not() {
        let a = Rect::new(0, 0, 100, 100);
        assert_eq!(intersect(&a, &Rect::new(50, 60, 100, 100)), Some(Rect::new(50, 60, 50, 40)));
        assert_eq!(intersect(&a, &Rect::new(100, 0, 10, 10)), None);
    }
}
