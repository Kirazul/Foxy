//! Foxy's own pointer: where his orange arrow is on screen, apart from the user's mouse.
//!
//! With the shared cursor (`FOXY_SHARED_CURSOR`, on unless set to `0`) Foxy never moves the user's pointer to
//! show what he does. Before each action `foxy-hands` plans a short eased glide here, and `foxy-face` draws the
//! arrow at [`frame`] on every animation frame, with a ripple for each [`press`]. The user keeps their own
//! pointer the whole time. Everything here is cheap and safe to call from any thread.
//!
//! The pointer is on screen only while Foxy uses the mouse: the first pointer action of a run makes it [`appear`]
//! (fading in near the target), it glides from target to target, and [`linger`] after the last one lets it fade out
//! a moment later. Typing, keys and UI Automation never call these, so they never show it.
//!
//! [`ink`] holds what Foxy shows without acting (Guide mode): pointing with a label, circles, arrows,
//! highlights and strokes drawn on a transparent overlay.

pub mod ink;

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Fade-in and fade-out times of the pointer.
pub const FADE_IN_MS: f64 = 140.0;
pub const FADE_OUT_MS: f64 = 260.0;
/// How long the pointer stays after the last pointer action before it starts to fade out.
pub const LINGER_MS: u64 = 700;

/// Glide length for the shortest and the longest moves.
const GLIDE_MIN_MS: f64 = 150.0;
const GLIDE_MAX_MS: f64 = 350.0;

/// Whether the shared cursor is on: everything but `0`, `false`, `off` or `no` in `FOXY_SHARED_CURSOR`.
pub fn enabled() -> bool {
    enabled_from(std::env::var("FOXY_SHARED_CURSOR").ok().as_deref())
}

/// [`enabled`] for a given setting value (None = not set).
pub fn enabled_from(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "false" | "off" | "no"))
}

/// One planned move: a quadratic Bézier from `from` to `to`, eased over `ms`.
#[derive(Clone, Copy, Debug)]
struct Glide {
    from: (f64, f64),
    ctrl: (f64, f64),
    to: (f64, f64),
    start: Instant,
    ms: f64,
}

impl Glide {
    fn at(&self, now: Instant) -> ((i32, i32), bool) {
        let t = now.saturating_duration_since(self.start).as_secs_f64() * 1000.0 / self.ms.max(1.0);
        if t >= 1.0 {
            return ((self.to.0.round() as i32, self.to.1.round() as i32), false);
        }
        let (x, y) = bezier(self.from, self.ctrl, self.to, ease(t));
        ((x.round() as i32, y.round() as i32), true)
    }
}

struct State {
    /// Where the arrow rests when no glide runs.
    at: (i32, i32),
    glide: Option<Glide>,
    /// Clicks so far: the face ripples when this changes.
    presses: u32,
    /// Alternates the side each glide bends to, so paths look natural without randomness.
    glides: u32,
    /// When the fade-in started, and the opacity it started from (0..=1).
    born: Instant,
    born_alpha: f64,
    /// When the fade-out starts (after [`linger`]); None while Foxy uses the pointer.
    leave_at: Option<Instant>,
}

impl State {
    fn new(at: (i32, i32), alpha: f64) -> State {
        State { at, glide: None, presses: 0, glides: 0, born: Instant::now(), born_alpha: alpha, leave_at: None }
    }

    /// Opacity at `now` (0..=1), and whether it has faded out completely.
    fn alpha(&self, now: Instant) -> (f64, bool) {
        let ms = |a: Instant, b: Instant| b.saturating_duration_since(a).as_secs_f64() * 1000.0;
        let shown = (self.born_alpha + (1.0 - self.born_alpha) * ms(self.born, now) / FADE_IN_MS).clamp(0.0, 1.0);
        match self.leave_at {
            Some(t) if now >= t => {
                let k = 1.0 - ms(t, now) / FADE_OUT_MS;
                ((shown * k).clamp(0.0, 1.0), k <= 0.0)
            }
            _ => (shown, false),
        }
    }

    /// Foxy uses the pointer again: a fade-out under way turns back into a fade-in from where it is.
    fn stay(&mut self, now: Instant) {
        if self.leave_at.take().is_some_and(|t| now >= t) {
            let (a, _) = self.alpha(now);
            self.born = now;
            self.born_alpha = a;
        }
    }
}

/// Where the pointer was last, so it reappears there for the next action.
static LAST: Mutex<Option<(i32, i32)>> = Mutex::new(None);

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Option<State>) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// What the face draws now: the arrow's hotspot, the press count, and whether it is gliding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub presses: u32,
    pub moving: bool,
    /// Opacity, 0..=255 (fading in or out).
    pub alpha: u8,
}

/// Shows Foxy's pointer at `at` at once, fully opaque.
pub fn show(at: (i32, i32)) {
    with(|s| *s = Some(State::new(at, 1.0)));
}

/// Makes the pointer appear for a pointer action: when hidden it fades in where it last was (or a little before
/// `toward`, so the glide shows where it goes); when fading out it comes back. Returns true when it was hidden.
pub fn appear(toward: (i32, i32)) -> bool {
    let now = Instant::now();
    let last = *LAST.lock().unwrap_or_else(|e| e.into_inner());
    with(|s| {
        if let Some(st) = s.as_mut() {
            let (_, gone) = st.alpha(now);
            if !gone {
                st.stay(now);
                return false;
            }
        }
        let start = last.filter(|&(x, y)| ((x - toward.0) as f64).hypot((y - toward.1) as f64) < 900.0).unwrap_or((toward.0 - 90, toward.1 - 70));
        *s = Some(State::new(start, 0.0));
        true
    })
}

/// After the last pointer action of a run: the pointer stays [`LINGER_MS`], then fades out (unless Foxy uses it
/// again meanwhile).
pub fn linger() {
    let now = Instant::now();
    with(|s| {
        if let Some(st) = s.as_mut()
            && st.leave_at.is_none()
        {
            st.leave_at = Some(now + Duration::from_millis(LINGER_MS));
        }
    });
}

/// Hides Foxy's pointer at once (the task ended).
pub fn hide() {
    with(|s| {
        if let Some(st) = s.take() {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(st.at);
        }
    });
}

/// True while Foxy's pointer is on screen (also while it fades out).
pub fn active() -> bool {
    let now = Instant::now();
    with(|s| s.as_ref().is_some_and(|st| !st.alpha(now).1))
}

/// Where the pointer is drawn now; None when hidden or faded out.
pub fn frame() -> Option<Frame> {
    let now = Instant::now();
    with(|s| {
        let st = s.as_ref()?;
        let (alpha, gone) = st.alpha(now);
        if gone {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(st.at);
            *s = None;
            return None;
        }
        let ((x, y), moving) = st.glide.map_or((st.at, false), |g| g.at(now));
        Some(Frame { x, y, presses: st.presses, moving, alpha: (alpha * 255.0).round() as u8 })
    })
}

/// Puts the pointer at `to` at once (no glide): it follows a stroke or a drag point by point.
pub fn jump(to: (i32, i32)) {
    let now = Instant::now();
    with(|s| {
        if let Some(st) = s.as_mut() {
            st.stay(now);
            st.glide = None;
            st.at = to;
        }
    });
}

/// Where the pointer is going (or rests): the point of the next action. None when hidden.
pub fn target() -> Option<(i32, i32)> {
    with(|s| s.as_ref().map(|s| s.at))
}

/// Glides the pointer from where it is now to `to` and returns how long the glide takes (zero when hidden or
/// already there). The caller waits that long before acting, so the action happens where the arrow arrives.
pub fn glide_to(to: (i32, i32)) -> Duration {
    let now = Instant::now();
    with(|s| {
        let Some(s) = s.as_mut() else { return Duration::ZERO };
        s.stay(now);
        let from = s.glide.map_or(s.at, |g| g.at(now).0);
        s.at = to;
        let (p0, p2) = ((from.0 as f64, from.1 as f64), (to.0 as f64, to.1 as f64));
        let d = (p2.0 - p0.0).hypot(p2.1 - p0.1);
        if d < 2.0 {
            s.glide = None;
            return Duration::ZERO;
        }
        s.glides = s.glides.wrapping_add(1);
        let side = if s.glides % 2 == 0 { 1.0 } else { -1.0 };
        let ms = glide_ms(d);
        s.glide = Some(Glide { from: p0, ctrl: control_point(p0, p2, side), to: p2, start: now, ms });
        Duration::from_secs_f64(ms / 1000.0)
    })
}

/// A click where the pointer is: the face shows a ripple.
pub fn press() {
    with(|s| {
        if let Some(s) = s.as_mut() {
            s.stay(Instant::now());
            s.presses = s.presses.wrapping_add(1);
        }
    });
}

/// Glide time for a distance: 150 + 55·log2(1 + d/50) ms, within 150..350 (a 100 px move takes ~240 ms).
pub fn glide_ms(distance: f64) -> f64 {
    (GLIDE_MIN_MS + 55.0 * (1.0 + distance.max(0.0) / 50.0).log2()).clamp(GLIDE_MIN_MS, GLIDE_MAX_MS)
}

/// Slow-fast-slow cubic easing on 0..=1.
fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// The midpoint pushed sideways by min(60, 0.12·d), to `side` (±1): a gentle arc.
fn control_point(from: (f64, f64), to: (f64, f64), side: f64) -> (f64, f64) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let d = dx.hypot(dy);
    let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    if d < 1e-9 {
        return mid;
    }
    let bend = (d * 0.12).min(60.0) * side;
    (mid.0 - dy / d * bend, mid.1 + dx / d * bend)
}

fn bezier(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), t: f64) -> (f64, f64) {
    let u = 1.0 - t;
    (u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0, u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_is_on_unless_turned_off() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("1")) && enabled_from(Some("on")) && enabled_from(Some("")));
        for off in ["0", "false", " OFF ", "no"] {
            assert!(!enabled_from(Some(off)), "{off}");
        }
    }

    #[test]
    fn glides_take_150_to_350_ms() {
        assert_eq!(glide_ms(0.0), 150.0);
        assert!((230.0..250.0).contains(&glide_ms(100.0)));
        assert!(glide_ms(400.0) > glide_ms(100.0));
        assert_eq!(glide_ms(5000.0), 350.0);
    }

    #[test]
    fn a_glide_bends_and_lands_on_target() {
        let g = Glide { from: (0.0, 0.0), ctrl: control_point((0.0, 0.0), (400.0, 0.0), 1.0), to: (400.0, 0.0), start: Instant::now(), ms: 300.0 };
        let ((x, y), moving) = g.at(g.start + Duration::from_millis(150));
        assert!(moving && (150..=250).contains(&x) && y.abs() > 10, "mid-way and off the straight line: {x},{y}");
        assert_eq!(g.at(g.start + Duration::from_millis(400)), ((400, 0), false));
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
    }

    #[test]
    fn pointer_state_follows_show_glide_press_hide() {
        // The only test touching the global state.
        show((10, 10));
        assert_eq!(frame(), Some(Frame { x: 10, y: 10, presses: 0, moving: false, alpha: 255 }));
        assert_eq!(glide_to((11, 10)), Duration::ZERO, "tiny moves jump");
        let d = glide_to((500, 300));
        assert!(d >= Duration::from_millis(150) && d <= Duration::from_millis(350));
        assert!(frame().unwrap().moving);
        press();
        assert_eq!(frame().unwrap().presses, 1);
        hide();
        assert!(frame().is_none() && !active());
        assert_eq!(glide_to((0, 0)), Duration::ZERO, "nothing to move while hidden");

        // A pointer action makes it appear (fading in) where it was last; linger lets it fade out later.
        assert!(appear((600, 300)));
        let f = frame().unwrap();
        assert_eq!((f.x, f.y), (500, 300), "it comes back where it left");
        assert!(f.alpha < 128, "fading in: {}", f.alpha);
        assert!(!appear((600, 300)), "already there");
        jump((610, 305));
        assert_eq!((frame().unwrap().x, frame().unwrap().y), (610, 305));
        std::thread::sleep(Duration::from_millis(FADE_IN_MS as u64 + 20));
        assert_eq!(frame().unwrap().alpha, 255);
        linger();
        assert!(active(), "it lingers first");
        std::thread::sleep(Duration::from_millis(LINGER_MS + FADE_OUT_MS as u64 / 2));
        let fading = frame().unwrap().alpha;
        assert!(fading > 0 && fading < 255, "fading out: {fading}");
        // Used again while fading out: it comes back from the current opacity, no blink.
        assert!(!appear((620, 305)));
        let back = frame().unwrap().alpha;
        assert!(back >= fading.saturating_sub(10), "{back} vs {fading}");
        linger();
        std::thread::sleep(Duration::from_millis(LINGER_MS + FADE_OUT_MS as u64 + 40));
        assert!(frame().is_none() && !active(), "gone after the fade");
        hide();
    }

    #[test]
    fn opacity_ramps_in_and_out() {
        let t0 = Instant::now();
        let mut st = State::new((0, 0), 0.0);
        st.born = t0;
        assert_eq!(st.alpha(t0), (0.0, false));
        assert!((st.alpha(t0 + Duration::from_millis(70)).0 - 0.5).abs() < 0.01);
        assert_eq!(st.alpha(t0 + Duration::from_millis(500)), (1.0, false));
        st.leave_at = Some(t0 + Duration::from_millis(1000));
        assert_eq!(st.alpha(t0 + Duration::from_millis(999)), (1.0, false));
        assert!((st.alpha(t0 + Duration::from_millis(1130)).0 - 0.5).abs() < 0.01);
        assert!(st.alpha(t0 + Duration::from_millis(1300)).1, "faded out");
    }
}
