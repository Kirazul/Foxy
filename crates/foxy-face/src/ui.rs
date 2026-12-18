//! The UI thread: a hidden main window that receives commands, the hotkeys, tray callbacks and the
//! animation timer, and routes them to the other modules.
//!
//! Every module keeps its state in a thread-local `RefCell` and only borrows it briefly. Window procedures
//! use `try_borrow_mut` and fall back to default handling when a Win32 call re-enters them.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, Sender, SyncSender};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HCURSOR,
    IDC_ARROW, KillTimer, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SPI_SETWORKAREA,
    SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASS_STYLES, WNDCLASSEXW, WNDPROC, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::{FaceCmd, FaceEvent, bubble, card, cursor, fox, guard, hit, hotkey, onboarding, overlay, popup, settings, tray, win};

/// Posted to the main window when a command is waiting in the channel.
pub const WM_FACE_CMD: u32 = WM_APP + 1;
/// Tray icon callback message.
pub const WM_FACE_TRAY: u32 = WM_APP + 2;

const TIMER_ANIM: usize = 1;
pub const TIMER_HOTKEY: usize = 2;
pub const TIMER_VOICE_KEY: usize = 3;
/// The window watchdog ([`guard::tick`]).
const TIMER_GUARD: usize = 4;
const GUARD_MS: u32 = 250;
/// ~60 fps; Windows rounds timers to its tick anyway, and frames are computed from elapsed time.
const FRAME_MS: u32 = 15;

thread_local! {
    static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static EVENTS: RefCell<Option<Sender<FaceEvent>>> = const { RefCell::new(None) };
    static COMMANDS: RefCell<Option<Receiver<FaceCmd>>> = const { RefCell::new(None) };
    static ANIMATING: Cell<bool> = const { Cell::new(false) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

/// The hidden main window.
pub fn main_hwnd() -> HWND {
    MAIN.with(Cell::get)
}

/// Send an event to the app (ignored if the app stopped listening).
pub fn emit(ev: FaceEvent) {
    EVENTS.with(|e| {
        if let Some(tx) = e.borrow().as_ref() {
            let _ = tx.send(ev);
        }
    });
}

/// Make sure the animation timer runs. It stops itself once nothing moves, so idle costs nothing.
pub fn wake() {
    if !ANIMATING.with(Cell::get) {
        ANIMATING.with(|a| a.set(true));
        // SAFETY: timer on our own window.
        unsafe { SetTimer(Some(main_hwnd()), TIMER_ANIM, FRAME_MS, None) };
    }
}

/// Register a window class with the arrow cursor. Returns the class name to pass to `CreateWindowExW`.
pub fn register_class(name: &'static str, proc: WNDPROC) -> Vec<u16> {
    register_class_styled(name, proc, WNDCLASS_STYLES(0))
}

/// [`register_class`] with extra class styles (e.g. `CS_DROPSHADOW`).
pub fn register_class_styled(name: &'static str, proc: WNDPROC, extra: WNDCLASS_STYLES) -> Vec<u16> {
    let cls = win::wide(name);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | extra,
        lpfnWndProc: proc,
        hInstance: win::hinstance(),
        // SAFETY: loading a stock cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or(HCURSOR::default()),
        lpszClassName: PCWSTR(cls.as_ptr()),
        ..Default::default()
    };
    // SAFETY: wc is fully initialised and cls outlives the call (the class copies the name).
    unsafe { RegisterClassExW(&wc) };
    cls
}

/// Create a top-level window of a registered class.
pub fn create(class: &[u16], ex: WINDOW_EX_STYLE, style: WINDOW_STYLE) -> anyhow::Result<HWND> {
    // SAFETY: the class name is null-terminated and registered on this thread.
    let hwnd = unsafe {
        CreateWindowExW(ex, PCWSTR(class.as_ptr()), PCWSTR::null(), style, 0, 0, 1, 1, None, None, Some(win::hinstance()), None)
    }?;
    Ok(hwnd)
}

/// The UI thread body: set up every window, report readiness, then pump messages until Quit.
pub fn run(rx: Receiver<FaceCmd>, events: Sender<FaceEvent>, ready: SyncSender<Result<isize, String>>) {
    // Whatever happens on this thread, never leave the orange cursor behind.
    struct CursorGuard;
    impl Drop for CursorGuard {
        fn drop(&mut self) {
            if cursor::skin_on() {
                cursor::restore_system_cursors();
            }
        }
    }
    let _guard = CursorGuard;

    // SAFETY: per-thread DPI awareness for every window this thread creates (physical pixels everywhere).
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    EVENTS.with(|e| *e.borrow_mut() = Some(events));
    COMMANDS.with(|c| *c.borrow_mut() = Some(rx));

    match setup() {
        Ok(hwnd) => {
            let _ = ready.send(Ok(hwnd.0 as isize));
        }
        Err(e) => {
            let _ = ready.send(Err(format!("{e:#}")));
            return;
        }
    }

    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns the windows.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn setup() -> anyhow::Result<HWND> {
    let cls = register_class("FoxyFaceMain", Some(main_proc));
    let hwnd = create(&cls, WS_EX_TOOLWINDOW, WS_POPUP)?;
    MAIN.with(|m| m.set(hwnd));
    let tb = win::wide("TaskbarCreated");
    // SAFETY: null-terminated string.
    TASKBAR_CREATED.with(|t| t.set(unsafe { RegisterWindowMessageW(PCWSTR(tb.as_ptr())) }));

    overlay::init()?;
    bubble::init()?;
    fox::init()?;
    card::init()?;
    popup::init()?;
    settings::init(popup::hwnds().0)?;
    onboarding::init()?;
    hotkey::register_all(hwnd);
    tray::init(hwnd);
    // SAFETY: timer on our own window, for as long as it lives.
    unsafe { SetTimer(Some(hwnd), TIMER_GUARD, GUARD_MS, None) };
    Ok(hwnd)
}

/// Run every queued command.
fn drain() {
    if DRAINING.with(|d| d.replace(true)) {
        return;
    }
    loop {
        let cmd = COMMANDS.with(|c| c.borrow().as_ref().and_then(|rx| rx.try_recv().ok()));
        let Some(cmd) = cmd else { break };
        handle(cmd);
        if QUITTING.with(Cell::get) {
            break;
        }
    }
    DRAINING.with(|d| d.set(false));
}

fn handle(cmd: FaceCmd) {
    match cmd {
        FaceCmd::Enter { target } => overlay::enter(target),
        FaceCmd::Target(r) => {
            overlay::target(r);
            popup::set_target(r);
        }
        FaceCmd::Pose(p) => {
            overlay::pose(p);
            popup::set_pose(p);
        }
        FaceCmd::Paused(on) => popup::set_paused(on),
        FaceCmd::TaskStatus(st) => popup::set_task_status(st),
        FaceCmd::Control(view) => popup::set_control(view),
        FaceCmd::Mode(m) => popup::set_mode(m),
        FaceCmd::VoiceModels(list) => settings::voice_models(list),
        FaceCmd::Ollama(info) => settings::ollama(info),
        FaceCmd::Say(text) => bubble::say(&text),
        FaceCmd::SayReachable(text) => bubble::say_with(&text, true),
        FaceCmd::Leave => {
            bubble::say("");
            overlay::leave();
        }
        FaceCmd::Approve { id, text } => card::ask(id, &text),
        FaceCmd::CancelApproval(id) => card::cancel(id),
        FaceCmd::ShowPopup => popup::show(false),
        FaceCmd::ShowChat => popup::show_card(),
        FaceCmd::HidePopup => popup::hide(false),
        FaceCmd::Mic(m) => mic(m),
        FaceCmd::MicNote(note) => popup::set_note(&note),
        FaceCmd::WakeUp => popup::listen(),
        FaceCmd::VoiceEngine(e) => settings::voice_engine(e),
        FaceCmd::SetInput(text) => popup::set_input(&text),
        FaceCmd::SendInput => popup::send_input(),
        FaceCmd::Log(line) => {
            cursor::on_log(&line);
            popup::log(&line);
        }
        FaceCmd::Busy(on) => {
            hit::set_busy(on);
            popup::set_busy(on);
            fox::sync();
        }
        FaceCmd::CursorSkin(on) => {
            if on {
                if !cursor::apply_skin() {
                    eprintln!("foxy-face: could not set the cursor skin");
                }
            } else {
                cursor::restore_system_cursors();
            }
        }
        FaceCmd::ShowSettings(s) => settings::show(s),
        FaceCmd::Models(list) => {
            settings::models(&list);
            onboarding::models(&list);
        }
        FaceCmd::SetHotkey(spec) => set_hotkey(hotkey::Which::Main, &spec),
        FaceCmd::SetVoiceHotkey(spec) => set_hotkey(hotkey::Which::Voice, &spec),
        FaceCmd::Restyle => {
            popup::restyle();
            relanguage();
        }
        FaceCmd::ShowWelcome(s) => onboarding::show(s),
        FaceCmd::SignedIn { id, result } => {
            settings::signed_in(id, &result);
            onboarding::signed_in(id, &result);
        }
        FaceCmd::LocalServers(found) => {
            settings::local(&found);
            onboarding::local(&found);
        }
        FaceCmd::Quit => quit(),
    }
    sync_anchor();
}

/// The mic changed. The chat always follows it. With the chat closed, Foxy listens from the screen edge instead:
/// he peeks in with his ears up and his bubble shows "Listening…" with the level, then a short wait while the
/// words become text; if nothing came of the take (and no task keeps him there), he leaves again.
fn mic(m: crate::Mic) {
    use crate::Mic;
    popup::set_mic(m);
    match m {
        Mic::Listening if !popup::is_visible() => {
            overlay::enter(None);
            overlay::pose(foxy_core::Pose::Curious);
            bubble::listening();
        }
        Mic::Transcribing if bubble::in_voice() => bubble::transcribing(),
        // (`end_voice` clears the bubble's "Listening…" and says whether it was still there.)
        Mic::Off if bubble::end_voice() && !popup::is_busy() => overlay::leave(),
        _ => {}
    }
}

/// Register a new global shortcut; the tray tooltip follows, and Settings shows why if the combo is taken.
fn set_hotkey(which: hotkey::Which, spec: &str) {
    match hotkey::set(main_hwnd(), which, spec) {
        Ok(_) => tray::refresh(),
        Err(e) => settings::hotkey_failed(which, &e),
    }
}

/// Tell the bubble and the card where Foxy is now (after any overlay change).
pub fn sync_anchor() {
    if let Some(anchor) = overlay::take_anchor_change() {
        bubble::set_anchor(anchor);
        card::set_anchor(anchor);
    }
}

/// Shut everything down: cursor, tray, hotkey, windows, then the message loop. Runs once.
/// The interface language changed: every window takes the new words (and fonts) now.
pub fn relanguage() {
    popup::relanguage();
    settings::relanguage();
    onboarding::relanguage();
    tray::refresh();
}

pub fn quit() {
    if QUITTING.with(|q| q.replace(true)) {
        return;
    }
    if cursor::skin_on() {
        cursor::restore_system_cursors();
    }
    card::deny_all();
    tray::remove();
    hotkey::unregister_all(main_hwnd());
    overlay::destroy();
    fox::destroy();
    bubble::destroy();
    card::destroy();
    popup::destroy();
    settings::destroy();
    onboarding::destroy();
    emit(FaceEvent::Quit);
    // SAFETY: our own window; WM_DESTROY ends the loop.
    let _ = unsafe { DestroyWindow(main_hwnd()) };
}

fn tick() {
    let now = std::time::Instant::now();
    let a = overlay::tick(now);
    sync_anchor();
    fox::sync();
    let b = bubble::tick(now);
    let c = popup::tick();
    let d = guard::repay();
    if !a && !b && !c && !d {
        ANIMATING.with(|x| x.set(false));
        // SAFETY: our own timer.
        let _ = unsafe { KillTimer(Some(main_hwnd()), TIMER_ANIM) };
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_FACE_CMD => {
            drain();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ANIM => {
            tick();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_GUARD => {
            guard::tick();
            popup::watch();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_HOTKEY => {
            hotkey::poll(hwnd, hotkey::Which::Main);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_VOICE_KEY => {
            hotkey::poll(hwnd, hotkey::Which::Voice);
            LRESULT(0)
        }
        hotkey::WM_KEY_WATCH => {
            hotkey::observed(hwnd, wp.0, lp.0 != 0);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(which) = hotkey::Which::from_id(wp.0)
                && !settings::hotkey_pressed(which)
            {
                hotkey::pressed(hwnd, which);
            }
            LRESULT(0)
        }
        WM_FACE_TRAY => {
            tray::callback(hwnd, lp);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            overlay::refresh_geometry();
            sync_anchor();
            LRESULT(0)
        }
        WM_SETTINGCHANGE if wp.0 as u32 == SPI_SETWORKAREA.0 => {
            overlay::refresh_geometry();
            sync_anchor();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // Windows switched apps between light and dark ("ImmersiveColorSet"), or the environment changed.
            popup::restyle();
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.with(Cell::get) => {
            tray::readd(hwnd);
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
