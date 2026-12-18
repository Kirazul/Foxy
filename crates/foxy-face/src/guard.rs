//! One rule for every Foxy window: it is either hidden, or on screen with its content painted.
//!
//! Why this exists: a window that is shown but whose `WM_PAINT` drew nothing stays on screen as an empty shape
//! (the chat as a dark-grey rounded bar, Settings as a bare 1-px frame over the wallpaper), and nothing ever
//! fixes it. That happens when a paint arrives while the window's state is borrowed (a nested message loop, for
//! example a shell call inside a handler) or when drawing fails, because `BeginPaint`/`EndPaint` still mark the
//! window as painted.
//!
//! Each window registers here and reports how its paints went:
//! - [`skipped`]: a paint could not draw. The window is invalidated again on the next frame, so it is painted
//!   as soon as its state is free.
//! - [`painted`] / [`presented`]: the content is on screen.
//! - [`showing`]: the window is about to appear (its content is not painted yet).
//!
//! A watchdog ([`tick`], from the UI thread's timer) then checks, for every registered window, that what is on
//! screen matches what the window's module believes: a window on screen that its module thinks is closed is
//! hidden; a module that thinks its window is open while it is gone is told it is closed; a window still not
//! painted shortly after it appeared is painted right away, and closed if even that fails. Every repair is
//! logged (`foxy-face: guard: …`).

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible, SW_HIDE, ShowWindow};

/// How the window gets its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `WM_PAINT` into the window (the chat, Settings, the welcome window).
    Painted,
    /// `UpdateLayeredWindow` (the bubble, the approval card): the pixels stay until the next present.
    Layered,
}

/// A paint that has not landed this long after the window appeared is forced.
const FORCE_AFTER: Duration = Duration::from_millis(150);
/// A window still empty this long after it appeared is closed.
const GIVE_UP_AFTER: Duration = Duration::from_millis(1200);

struct Entry {
    hwnd: isize,
    name: &'static str,
    kind: Kind,
    /// Whether the module believes the window is open (None: its state is busy, ask again later).
    open: fn() -> Option<bool>,
    /// The module's own close (state and window), without moving the foreground.
    close: fn(),
    /// When the window last started to appear (None: not since it was hidden).
    shown_at: Option<Instant>,
    /// Its content is on screen.
    painted: bool,
}

thread_local! {
    static ENTRIES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    /// Windows whose last paint could not draw: invalidated again on the next frame.
    static DEBT: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// Counters (any thread), for the stress test and logs.
pub static SKIPPED: AtomicU32 = AtomicU32::new(0);
pub static REPAIRS: AtomicU32 = AtomicU32::new(0);

/// What the watchdog saw on its last round, readable from any thread (the stress test checks it).
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Seen {
    pub hwnd: isize,
    pub name: &'static str,
    pub layered: bool,
    pub on_screen: bool,
    pub open: Option<bool>,
    pub painted: bool,
}

static LAST: Mutex<Vec<Seen>> = Mutex::new(Vec::new());

/// The watchdog's last round (see [`Seen`]).
#[doc(hidden)]
pub fn last_round() -> Vec<Seen> {
    LAST.lock().map(|l| l.clone()).unwrap_or_default()
}

/// Watch `hwnd` (`name` for logs).
pub fn register(hwnd: HWND, name: &'static str, kind: Kind, open: fn() -> Option<bool>, close: fn()) {
    ENTRIES.with(|e| {
        e.borrow_mut().push(Entry { hwnd: hwnd.0 as isize, name, kind, open, close, shown_at: None, painted: kind == Kind::Layered })
    });
}

fn update(hwnd: HWND, f: impl FnOnce(&mut Entry)) {
    ENTRIES.with(|e| {
        if let Ok(mut e) = e.try_borrow_mut()
            && let Some(en) = e.iter_mut().find(|en| en.hwnd == hwnd.0 as isize)
        {
            f(en);
        }
    });
}

/// `hwnd` is about to be shown (or re-shown at a new size): its content is not painted yet.
pub fn showing(hwnd: HWND) {
    update(hwnd, |e| {
        e.shown_at = Some(Instant::now());
        if e.kind == Kind::Painted {
            e.painted = false;
        }
    });
}

/// A `WM_PAINT` drew the whole window.
pub fn painted(hwnd: HWND) {
    update(hwnd, |e| e.painted = true);
}

/// The end of a `WM_PAINT`: [`painted`] if it drew, else [`skipped`].
pub fn report_paint(hwnd: HWND, drew: bool) {
    if drew { painted(hwnd) } else { skipped(hwnd) }
}

/// A layered window's present succeeded (`ok`) or failed. A present at (almost) zero opacity, the first frame
/// of a fade-in, counts as not painted yet: if the fade then stalls, the window is invisible but on screen.
pub fn presented(hwnd: HWND, ok: bool) {
    update(hwnd, |e| e.painted = ok);
}

/// [`presented`] at overall opacity `alpha`.
pub fn presented_at(hwnd: HWND, ok: bool, alpha: u8) {
    presented(hwnd, ok && alpha >= 8);
}

/// A `WM_PAINT` could not draw (`BeginPaint`/`EndPaint` already validated the window): paint it again on the
/// next frame.
pub fn skipped(hwnd: HWND) {
    SKIPPED.fetch_add(1, Ordering::Relaxed);
    update(hwnd, |e| e.painted = false);
    DEBT.with(|d| {
        if let Ok(mut d) = d.try_borrow_mut()
            && !d.contains(&(hwnd.0 as isize))
        {
            d.push(hwnd.0 as isize);
        }
    });
    crate::ui::wake();
}

/// Ask again for the paints that could not draw. Returns true while some are still owed (keep the frames going).
pub fn repay() -> bool {
    let owed: Vec<isize> = DEBT.with(|d| d.try_borrow_mut().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default());
    for h in &owed {
        // SAFETY: our own window (or a dead handle, which InvalidateRect rejects).
        unsafe {
            let _ = InvalidateRect(Some(HWND(*h as *mut _)), None, false);
        }
    }
    !owed.is_empty()
}

/// What the watchdog should do about one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Fine,
    /// On screen while its module says it is closed: hide the window.
    HideStray,
    /// Gone from the screen while its module says it is open: let the module close.
    Forget,
    /// On screen and not painted yet: paint it now.
    Paint,
    /// On screen and still empty after a forced paint: close it.
    Close,
}

/// Pure: the watchdog's rule for a window that is `on_screen` while its module says `open`, `painted` or not,
/// `since` it last appeared.
pub(crate) fn verdict(on_screen: bool, open: bool, painted: bool, since: Option<Duration>) -> Verdict {
    match (on_screen, open) {
        (true, false) => Verdict::HideStray,
        (false, true) => Verdict::Forget,
        (false, false) => Verdict::Fine,
        (true, true) if painted => Verdict::Fine,
        (true, true) => match since {
            Some(s) if s >= GIVE_UP_AFTER => Verdict::Close,
            Some(s) if s >= FORCE_AFTER => Verdict::Paint,
            Some(_) => Verdict::Fine,
            // Never seen appear (shown before registering, or by someone else): paint it, then judge.
            None => Verdict::Paint,
        },
    }
}

/// A repair the watchdog decided on: the window, its name, how it paints, how to close it, and what to do.
type Act = (isize, &'static str, Kind, fn(), Verdict);

/// The watchdog: run every few hundred milliseconds on the UI thread, outside any window's state borrow.
pub fn tick() {
    let now = Instant::now();
    // Decide with the list borrowed, act after (acting re-enters window procedures).
    let mut acts: Vec<Act> = Vec::new();
    let mut seen = Vec::new();
    ENTRIES.with(|e| {
        let Ok(mut e) = e.try_borrow_mut() else { return };
        // SAFETY: plain queries; dead handles are dropped.
        e.retain(|en| unsafe { IsWindow(Some(HWND(en.hwnd as *mut _))) }.as_bool());
        for en in e.iter_mut() {
            // SAFETY: plain query on our own window.
            let on_screen = unsafe { IsWindowVisible(HWND(en.hwnd as *mut _)) }.as_bool();
            let open = (en.open)();
            seen.push(Seen { hwnd: en.hwnd, name: en.name, layered: en.kind == Kind::Layered, on_screen, open, painted: en.painted });
            let Some(open) = open else { continue };
            if on_screen && en.shown_at.is_none() {
                en.shown_at = Some(now);
            }
            if !on_screen {
                en.shown_at = None;
            }
            let v = verdict(on_screen, open, en.painted, en.shown_at.map(|t| now.saturating_duration_since(t)));
            if v != Verdict::Fine {
                acts.push((en.hwnd, en.name, en.kind, en.close, v));
            }
        }
    });
    if let Ok(mut l) = LAST.lock() {
        *l = seen;
    }
    for (h, name, kind, close, v) in acts {
        let hwnd = HWND(h as *mut _);
        // A layered window mid-fade is not a repair yet; everything else is.
        if !(v == Verdict::Paint && kind == Kind::Layered) {
            REPAIRS.fetch_add(1, Ordering::Relaxed);
        }
        match v {
            Verdict::Fine => {}
            Verdict::HideStray => {
                eprintln!("foxy-face: guard: the {name} was on screen while closed; hidden");
                // SAFETY: our own window.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            Verdict::Forget => {
                eprintln!("foxy-face: guard: the {name} was hidden behind its back; marked closed");
                close();
            }
            Verdict::Paint if kind == Kind::Painted => {
                // SAFETY: our own window; outside every state borrow, so the paint can draw now.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    let _ = UpdateWindow(hwnd);
                }
            }
            // A layered window presents from its own frames (a fade-in, typing): make sure they run, and close
            // it at the deadline if they still do not land.
            Verdict::Paint => crate::ui::wake(),
            Verdict::Close => {
                eprintln!("foxy-face: guard: the {name} stayed empty on screen; closed");
                close();
                // SAFETY: our own window (the module's close normally did this already).
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
    }
}

/// For tests: is `hwnd` registered and painted?
#[doc(hidden)]
pub fn is_painted(hwnd: HWND) -> Option<bool> {
    ENTRIES.with(|e| e.borrow().iter().find(|en| en.hwnd == hwnd.0 as isize).map(|en| en.painted))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Option<Duration> = |ms| Some(Duration::from_millis(ms));

    #[test]
    fn a_window_is_hidden_or_painted() {
        assert_eq!(verdict(false, false, false, None), Verdict::Fine);
        assert_eq!(verdict(true, true, true, MS(5_000)), Verdict::Fine);
        assert_eq!(verdict(true, false, true, MS(10)), Verdict::HideStray, "closed means off the screen");
        assert_eq!(verdict(false, true, true, None), Verdict::Forget, "a module never thinks a hidden window is open");
        assert_eq!(verdict(true, true, false, MS(20)), Verdict::Fine, "a fresh window gets a moment to paint");
        assert_eq!(verdict(true, true, false, MS(200)), Verdict::Paint);
        assert_eq!(verdict(true, true, false, None), Verdict::Paint);
        assert_eq!(verdict(true, true, false, MS(1500)), Verdict::Close, "never left on screen empty");
    }

    /// Every show / hide / fade / deactivate sequence, stepped through the watchdog: it never ends with a window
    /// on screen and empty, or on screen while its module thinks it is closed.
    #[test]
    fn no_sequence_ends_visible_but_empty() {
        #[derive(Clone, Copy, Debug)]
        enum Ev {
            Show,
            Hide,
            PaintOk,
            PaintSkipped,
            HideLost,
            ShowBehindBack,
            HideBehindBack,
            Wait(u64),
        }
        use Ev::*;
        let all = [Show, Hide, PaintOk, PaintSkipped, HideLost, ShowBehindBack, HideBehindBack, Wait(100), Wait(400)];
        // A tiny model of a window, its module and the watchdog (with paints that work once forced).
        #[derive(Clone, Copy, Debug, Default)]
        struct W {
            on_screen: bool,
            open: bool,
            painted: bool,
            since: Option<u64>,
            t: u64,
            /// Paints fail until the watchdog forces one outside the borrow.
            stuck: bool,
        }
        fn step(w: &mut W, ev: Ev) {
            match ev {
                Show => {
                    w.open = true;
                    w.on_screen = true;
                    w.painted = false;
                    w.since = Some(w.t);
                }
                Hide => {
                    w.open = false;
                    w.on_screen = false;
                }
                PaintOk if w.on_screen && !w.stuck => w.painted = true,
                PaintOk => {}
                PaintSkipped => {
                    w.painted = false;
                    w.stuck = true;
                }
                // The module's state was borrowed: the state says closed, the window stays.
                HideLost => w.open = false,
                ShowBehindBack => w.on_screen = true,
                HideBehindBack => w.on_screen = false,
                Wait(ms) => {
                    // The watchdog runs every 100 ms meanwhile.
                    for _ in 0..ms / 100 {
                        w.t += 100;
                        if w.on_screen && w.since.is_none() {
                            w.since = Some(w.t);
                        }
                        if !w.on_screen {
                            w.since = None;
                        }
                        match verdict(w.on_screen, w.open, w.painted, w.since.map(|s| Duration::from_millis(w.t - s))) {
                            Verdict::Fine => {}
                            Verdict::HideStray => w.on_screen = false,
                            Verdict::Forget => w.open = false,
                            // Outside the borrow a forced paint always draws.
                            Verdict::Paint => {
                                w.stuck = false;
                                w.painted = true;
                            }
                            Verdict::Close => {
                                w.open = false;
                                w.on_screen = false;
                            }
                        }
                    }
                }
            }
        }
        // Every sequence of four events, then a settle.
        let mut n = 0;
        for a in all {
            for b in all {
                for c in all {
                    for d in all {
                        let mut w = W::default();
                        for ev in [a, b, c, d, Wait(400), Wait(400)] {
                            step(&mut w, ev);
                        }
                        assert!(!(w.on_screen && !w.painted), "visible but empty after {:?}", [a, b, c, d]);
                        assert!(!(w.on_screen && !w.open), "visible while closed after {:?}", [a, b, c, d]);
                        assert!(!(w.open && !w.on_screen), "open but gone after {:?}", [a, b, c, d]);
                        n += 1;
                    }
                }
            }
        }
        assert_eq!(n, 9usize.pow(4));
    }
}
