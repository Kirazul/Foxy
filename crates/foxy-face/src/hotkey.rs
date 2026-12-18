//! The global hotkeys: Foxy's (tap to type, hold to talk) and the voice shortcut (hold to talk, tap for
//! hands-free).
//!
//! Each is a `RegisterHotKey` with its own id. On `WM_HOTKEY` its key is watched until released, two ways: a
//! timer on the UI thread every 25 ms, and a small watcher thread that posts the hold and the release to it. The
//! thread is what makes the release reliable: WM_TIMER only comes when the UI thread's queue is empty and can
//! be held back for long while it is busy (a modal loop, a burst of posted messages), so push-to-talk could
//! keep listening after the key was let go. A posted message is never held back that way.
//!
//! - **Foxy's hotkey** (FOXY_HOTKEY, else Win+Shift+F, else Ctrl+Alt+F): released before 350 ms is a tap (quick
//!   bar; a second tap soon after opens the full chat; a later tap closes it); held longer is push-to-talk.
//! - **Voice shortcut** (FOXY_VOICE_HOTKEY, else Ctrl+Alt+Space, else Ctrl+Alt+V): listening starts at once, so
//!   no word is lost. Held longer than 350 ms, letting go sends (push-to-talk); a quick tap keeps listening
//!   hands-free until a pause or the next tap. A press while listening stops and sends.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_APP};

use crate::{FaceEvent, Mic, popup, ui};

const HOLD_MS: u128 = 350;
const POLL_MS: u32 = 25;
/// How often the watcher thread looks at the key.
const WATCH_MS: u64 = 15;
/// The watcher thread's report to the UI thread: wParam = which shortcut, lParam = 1 still down (the hold
/// threshold passed), 0 released.
pub const WM_KEY_WATCH: u32 = WM_APP + 31;

/// One count per shortcut: a new press makes the last press's watcher stop.
static WATCH_GEN: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Which of the two shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Main,
    Voice,
}

impl Which {
    pub const ALL: [Which; 2] = [Which::Main, Which::Voice];

    /// The `RegisterHotKey` id (WM_HOTKEY's wParam).
    pub fn id(self) -> i32 {
        match self {
            Which::Main => 0xF0C5,
            Which::Voice => 0xF0C6,
        }
    }

    /// The id's shortcut, if it is one of ours.
    pub fn from_id(id: usize) -> Option<Which> {
        Which::ALL.into_iter().find(|w| w.id() as usize == id)
    }

    /// The timer that polls the key while it is down.
    pub fn timer(self) -> usize {
        match self {
            Which::Main => ui::TIMER_HOTKEY,
            Which::Voice => ui::TIMER_VOICE_KEY,
        }
    }

    /// The setting that names the user's choice.
    fn env(self) -> &'static str {
        match self {
            Which::Main => "FOXY_HOTKEY",
            Which::Voice => "FOXY_VOICE_HOTKEY",
        }
    }

    /// Tried in order when the user's choice is unset or taken.
    fn defaults(self) -> [(HOT_KEY_MODIFIERS, u32); 2] {
        match self {
            Which::Main => [(MOD_WIN | MOD_SHIFT, b'F' as u32), (MOD_CONTROL | MOD_ALT, b'F' as u32)],
            Which::Voice => [(MOD_CONTROL | MOD_ALT, 0x20), (MOD_CONTROL | MOD_ALT, b'V' as u32)],
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// One registration and its key-watching state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Slot {
    /// The registered combination (None: nothing registered).
    combo: Option<(HOT_KEY_MODIFIERS, u32)>,
    /// When the key went down, while it is being watched.
    down_at: Option<Instant>,
    /// Held past [`HOLD_MS`] (push-to-talk).
    holding: bool,
    /// This press already did its job (it stopped a take); its release does nothing more.
    spent: bool,
}

thread_local! {
    static SLOTS: RefCell<[Slot; 2]> = const { RefCell::new([Slot { combo: None, down_at: None, holding: false, spent: false }; 2]) };
}

/// Labels of the registered shortcuts ("" if none), readable from any thread.
static LABELS: Mutex<[String; 2]> = Mutex::new([String::new(), String::new()]);

fn slot(which: Which) -> Slot {
    SLOTS.with(|s| s.borrow()[which.index()])
}

fn update(which: Which, f: impl FnOnce(&mut Slot)) {
    SLOTS.with(|s| f(&mut s.borrow_mut()[which.index()]));
}

/// Parse a shortcut such as "Ctrl+Alt+F", "Win+Shift+Space" or "ctrl + alt + f1". At least one of Ctrl, Alt
/// or Win is required, so a plain key can never be stolen from every app.
pub fn parse(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()).filter(|p| !p.is_empty()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" | "meta" | "super" => mods |= MOD_WIN,
            k if key.is_none() => key = Some(vk(k)?),
            _ => return None,
        }
    }
    let strong = (mods.0 & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_WIN.0)) != 0;
    if strong { key.map(|k| (mods, k)) } else { None }
}

fn vk(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return Some(b[0].to_ascii_uppercase() as u32);
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0x70 + n - 1);
    }
    Some(match name {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "backquote" | "`" => 0xC0,
        "pause" => 0x13,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        _ => return None,
    })
}

/// The label shown to the user for a parsed shortcut, e.g. "Ctrl+Alt+F".
pub fn label(mods: HOT_KEY_MODIFIERS, key: u32) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (m, n) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if mods.0 & m.0 != 0 {
            parts.push(n.into());
        }
    }
    parts.push(match key {
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0xC0 => "`".into(),
        0x13 => "Pause".into(),
        0x2D => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        k => char::from_u32(k).map(String::from).unwrap_or_default(),
    });
    parts.join("+")
}

/// True when two shortcut specs name the same combination ("ctrl+alt+space" and "Ctrl+Alt+Space").
pub fn same(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(x), Some(y)) if x == y)
}

/// The label of the shortcut registered right now ("" if none), readable from any thread.
pub fn current_label(which: Which) -> String {
    LABELS.lock().map(|l| l[which.index()].clone()).unwrap_or_default()
}

fn set_label(which: Which, s: String) {
    if let Ok(mut l) = LABELS.lock() {
        l[which.index()] = s;
    }
}

fn try_register(hwnd: HWND, which: Which, mods: HOT_KEY_MODIFIERS, key: u32) -> bool {
    // SAFETY: registering a hotkey for our own window.
    let ok = unsafe { RegisterHotKey(Some(hwnd), which.id(), mods | MOD_NOREPEAT, key) }.is_ok();
    if ok {
        update(which, |s| s.combo = Some((mods, key)));
        set_label(which, label(mods, key));
    }
    ok
}

/// Change a shortcut at run time (Settings). On failure the previous one stays registered.
pub fn set(hwnd: HWND, which: Which, spec: &str) -> Result<String, String> {
    use foxy_core::i18n::{Msg, tf};
    let (mods, key) = parse(spec).ok_or_else(|| tf(Msg::HotkeyInvalid, &[("key", &spec)]))?;
    let other = match which {
        Which::Main => Which::Voice,
        Which::Voice => Which::Main,
    };
    if slot(other).combo == Some((mods, key)) {
        let msg = if other == Which::Main { Msg::HotkeyIsFoxys } else { Msg::HotkeyIsVoice };
        return Err(tf(msg, &[("key", &label(mods, key))]));
    }
    let old = slot(which).combo;
    if old == Some((mods, key)) {
        return Ok(label(mods, key));
    }
    unregister(hwnd, which);
    if try_register(hwnd, which, mods, key) {
        return Ok(label(mods, key));
    }
    if let Some((m, k)) = old {
        try_register(hwnd, which, m, k);
    }
    Err(tf(Msg::HotkeyTaken, &[("key", &label(mods, key))]))
}

/// Register both shortcuts on `hwnd` (Foxy's first). Each tries the user's setting if set and free, then its
/// defaults. Returns the labels ("" for one that could not be registered).
pub fn register_all(hwnd: HWND) -> [String; 2] {
    Which::ALL.map(|w| register(hwnd, w))
}

fn register(hwnd: HWND, which: Which) -> String {
    let saved = std::env::var(which.env()).ok().and_then(|s| parse(&s));
    for (mods, key) in saved.into_iter().chain(which.defaults()) {
        if try_register(hwnd, which, mods, key) {
            return label(mods, key);
        }
    }
    eprintln!("foxy-face: could not register the {which:?} shortcut (the saved one and the defaults are taken)");
    String::new()
}

fn unregister(hwnd: HWND, which: Which) {
    if slot(which).combo.is_some() {
        update(which, |s| s.combo = None);
        set_label(which, String::new());
        // SAFETY: our own registration.
        let _ = unsafe { UnregisterHotKey(Some(hwnd), which.id()) };
    }
}

/// Release both shortcuts (quitting).
pub fn unregister_all(hwnd: HWND) {
    for w in Which::ALL {
        unregister(hwnd, w);
    }
}

/// WM_HOTKEY: start watching the key.
pub fn pressed(hwnd: HWND, which: Which) {
    if slot(which).down_at.is_some() {
        return;
    }
    // The voice shortcut acts on the press: stop a running take, or start listening right away.
    let spent = which == Which::Voice && voice_press();
    update(which, |s| {
        s.down_at = Some(Instant::now());
        s.holding = false;
        s.spent = spent;
    });
    // SAFETY: timer on our own window.
    unsafe { SetTimer(Some(hwnd), which.timer(), POLL_MS, None) };
    if let Some((_, key)) = slot(which).combo {
        let generation = WATCH_GEN[which.index()].fetch_add(1, Ordering::SeqCst) + 1;
        let target = hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("foxy-key-watch".into()).spawn(move || watch(target, which, key, generation));
    }
}

/// Pure: what the watcher posts for a key that is `down` (or not) after `held` ms, once it already told about
/// the hold (`told_hold`): Some(true) the hold, Some(false) the release, None nothing yet.
fn watch_step(down: bool, held: u128, told_hold: bool) -> Option<bool> {
    match down {
        false => Some(false),
        true if !told_hold && held >= HOLD_MS => Some(true),
        true => None,
    }
}

/// The watcher thread: reports the hold and the release of `key` to the UI thread, then ends (also when a newer
/// press took over).
fn watch(target: isize, which: Which, key: u32, generation: u64) {
    watch_loop(
        || WATCH_GEN[which.index()].load(Ordering::SeqCst) == generation,
        // SAFETY: plain key-state query (works from any thread).
        || unsafe { GetAsyncKeyState(key as i32) } < 0,
        // SAFETY: posting to the UI thread's window; it fails harmlessly if the window is gone.
        |down| unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_KEY_WATCH, WPARAM(which.index()), LPARAM(down as isize)) }.is_ok(),
    );
}

/// [`watch`] with its three effects passed in: still the current press, is the key down, post a report.
fn watch_loop(current: impl Fn() -> bool, down: impl Fn() -> bool, post: impl Fn(bool) -> bool) {
    let start = Instant::now();
    let mut told_hold = false;
    loop {
        std::thread::sleep(Duration::from_millis(WATCH_MS));
        if !current() {
            return;
        }
        let Some(report) = watch_step(down(), start.elapsed().as_millis(), told_hold) else { continue };
        if !post(report) || !report {
            return;
        }
        told_hold = true;
    }
}

/// [`WM_KEY_WATCH`]: what the watcher thread saw.
pub fn observed(hwnd: HWND, index: usize, down: bool) {
    if let Some(which) = Which::ALL.into_iter().find(|w| w.index() == index) {
        step(hwnd, which, Some(down));
    }
}

/// The voice shortcut went down. Returns true when the press stopped a take (its release then does nothing).
fn voice_press() -> bool {
    match popup::mic() {
        Mic::Listening => {
            ui::emit(FaceEvent::VoiceStop);
            popup::set_mic(Mic::Transcribing);
            true
        }
        // Still turning the last take into text: one take at a time.
        Mic::Transcribing => true,
        Mic::Off => {
            ui::emit(FaceEvent::VoiceStart { hands_free: false });
            popup::listen();
            false
        }
    }
}

/// What a key release (or the hold threshold) means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gesture {
    /// Still down, not yet a hold.
    Wait,
    /// Just crossed the hold threshold.
    HoldStart,
    /// Released after a hold.
    HoldEnd,
    /// Released quickly.
    Tap,
    /// Released, nothing to do (the press already acted).
    Done,
}

/// Pure: the gesture for a key that is `down` (or not) after `held` ms.
fn gesture(s: &Slot, down: bool, held: u128) -> Gesture {
    match (down, s.holding) {
        _ if s.spent && !down => Gesture::Done,
        _ if s.spent => Gesture::Wait,
        (true, false) if held >= HOLD_MS => Gesture::HoldStart,
        (true, _) => Gesture::Wait,
        (false, true) => Gesture::HoldEnd,
        (false, false) => Gesture::Tap,
    }
}

/// Timer tick while a key is down.
pub fn poll(hwnd: HWND, which: Which) {
    step(hwnd, which, None);
}

/// The key is `down` (None: look now).
fn step(hwnd: HWND, which: Which, down: Option<bool>) {
    let s = slot(which);
    let (Some(t0), Some((_, key))) = (s.down_at, s.combo) else {
        update(which, |s| s.down_at = None);
        // SAFETY: our own timer.
        let _ = unsafe { KillTimer(Some(hwnd), which.timer()) };
        return;
    };
    // SAFETY: plain key-state query.
    let down = down.unwrap_or_else(|| unsafe { GetAsyncKeyState(key as i32) } < 0);
    let g = gesture(&s, down, t0.elapsed().as_millis());
    if !down {
        update(which, |s| s.down_at = None);
        // Its watcher (if still running) has nothing left to tell.
        WATCH_GEN[which.index()].fetch_add(1, Ordering::SeqCst);
        // SAFETY: our own timer.
        let _ = unsafe { KillTimer(Some(hwnd), which.timer()) };
    }
    match (which, g) {
        (_, Gesture::Wait | Gesture::Done) => {}
        (_, Gesture::HoldStart) => {
            update(which, |s| s.holding = true);
            // (The voice shortcut is already listening since its press; one take at a time.)
            if which == Which::Main && popup::mic() != Mic::Transcribing {
                ui::emit(FaceEvent::VoiceStart { hands_free: false });
                popup::listen();
            }
            popup::until(popup::UNTIL_RELEASE);
        }
        (_, Gesture::HoldEnd) => {
            ui::emit(FaceEvent::VoiceStop);
            popup::set_mic(Mic::Transcribing);
        }
        (Which::Main, Gesture::Tap) => {
            ui::emit(FaceEvent::HotkeyTap);
            popup::on_tap();
        }
        (Which::Voice, Gesture::Tap) => {
            ui::emit(FaceEvent::VoiceHandsFree);
            popup::until(popup::UNTIL_TAP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_labels_shortcuts() {
        let (m, k) = parse("ctrl + alt + f").unwrap();
        assert_eq!(label(m, k), "Ctrl+Alt+F");
        let (m, k) = parse("Win+Shift+Space").unwrap();
        assert_eq!(label(m, k), "Shift+Win+Space");
        assert_eq!(label(parse("Alt+F1").unwrap().0, parse("Alt+F1").unwrap().1), "Alt+F1");
        assert!(parse("Shift+F").is_none(), "needs Ctrl, Alt or Win");
        assert!(parse("F").is_none());
        assert!(parse("Ctrl+Alt+Nope").is_none());
        assert!(parse("Ctrl+A+B").is_none());
    }

    #[test]
    fn two_shortcuts_with_their_own_ids_settings_and_defaults() {
        assert_ne!(Which::Main.id(), Which::Voice.id());
        assert_ne!(Which::Main.timer(), Which::Voice.timer());
        for w in Which::ALL {
            assert_eq!(Which::from_id(w.id() as usize), Some(w));
        }
        assert_eq!(Which::from_id(1), None);
        assert_eq!((Which::Main.env(), Which::Voice.env()), ("FOXY_HOTKEY", "FOXY_VOICE_HOTKEY"));
        let labels = |w: Which| w.defaults().map(|(m, k)| label(m, k));
        assert_eq!(labels(Which::Main), ["Shift+Win+F", "Ctrl+Alt+F"]);
        assert_eq!(labels(Which::Voice), ["Ctrl+Alt+Space", "Ctrl+Alt+V"]);
        for (m, k) in Which::ALL.iter().flat_map(|w| w.defaults()) {
            assert_eq!(parse(&label(m, k)), Some((m, k)), "defaults round-trip through their labels");
        }
    }

    #[test]
    fn same_compares_combinations_not_spelling() {
        assert!(same("ctrl+alt+space", "Ctrl+Alt+Space"));
        assert!(same("Alt+Ctrl+V", "Ctrl+Alt+V"));
        assert!(!same("Ctrl+Alt+V", "Ctrl+Alt+F"));
        assert!(!same("", ""), "nothing is not a clash");
    }

    #[test]
    fn taps_holds_and_spent_presses() {
        let fresh = Slot::default();
        assert_eq!(gesture(&fresh, true, 100), Gesture::Wait);
        assert_eq!(gesture(&fresh, true, 350), Gesture::HoldStart);
        assert_eq!(gesture(&fresh, false, 120), Gesture::Tap);
        let held = Slot { holding: true, ..fresh };
        assert_eq!(gesture(&held, true, 900), Gesture::Wait);
        assert_eq!(gesture(&held, false, 900), Gesture::HoldEnd);
        let spent = Slot { spent: true, ..fresh };
        assert_eq!(gesture(&spent, true, 900), Gesture::Wait, "a press that stopped a take never starts a hold");
        assert_eq!(gesture(&spent, false, 900), Gesture::Done);
    }

    #[test]
    fn the_watcher_reports_the_hold_once_and_always_the_release() {
        assert_eq!(watch_step(true, 100, false), None);
        assert_eq!(watch_step(true, HOLD_MS, false), Some(true));
        assert_eq!(watch_step(true, 5_000, true), None, "the hold is told once");
        assert_eq!(watch_step(false, 30, false), Some(false), "a quick tap");
        assert_eq!(watch_step(false, 5_000, true), Some(false), "the release after a long hold");
        // What the UI thread makes of the two reports.
        let fresh = Slot::default();
        assert_eq!(gesture(&fresh, true, HOLD_MS), Gesture::HoldStart);
        assert_eq!(gesture(&Slot { holding: true, ..fresh }, false, 5_000), Gesture::HoldEnd);
    }

    /// A hold then a release: the watcher posts both, in order, and stops; a newer press stops it at once.
    #[test]
    fn the_watcher_posts_the_hold_and_the_release() {
        use std::sync::atomic::AtomicBool;
        let start = Instant::now();
        let posts = Mutex::new(Vec::new());
        watch_loop(|| true, || start.elapsed() < Duration::from_millis(HOLD_MS as u64 + 150), |d| {
            posts.lock().unwrap().push(d);
            true
        });
        assert_eq!(*posts.lock().unwrap(), vec![true, false]);
        let stale = AtomicBool::new(false);
        let posts = Mutex::new(Vec::new());
        watch_loop(|| !stale.swap(true, Ordering::SeqCst), || true, |d| {
            posts.lock().unwrap().push(d);
            true
        });
        assert!(posts.lock().unwrap().is_empty(), "a watcher of an older press says nothing");
    }

    #[test]
    fn slots_are_independent() {
        update(Which::Voice, |s| s.holding = true);
        assert!(slot(Which::Voice).holding);
        assert!(!slot(Which::Main).holding);
        update(Which::Voice, |s| s.holding = false);
    }
}
