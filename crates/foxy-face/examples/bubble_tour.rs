//! The speech bubble in every shape it takes, live next to the fox, with a screenshot of each and a few checks
//! (it fades out by itself and leaves nothing behind, it is click-through while Foxy drives the real pointer, a
//! click dismisses it, "Open chat" opens the chat). Run with:
//!
//! ```text
//! cargo run -p foxy-face --example bubble_tour -- dark <dir>
//! cargo run -p foxy-face --example bubble_tour -- light <dir>
//! ```
//!
//! Only this process's environment is changed (theme, no chat history, visible to screenshots, no shared
//! cursor). No input is injected: clicks are window messages posted to the bubble itself. Screenshots are BMPs.
//! Other DPIs (150 %, 200 %) are rendered offscreen by `cargo test -p foxy-face bubble::tests::gallery -- --ignored`
//! with `FOXY_BUBBLE_GALLERY=<dir>`.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use foxy_core::Rect;
use foxy_core::i18n::{self, Lang};
use foxy_face::{Face, FaceCmd, FaceEvent};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SM_CXSCREEN, SM_CYSCREEN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

const BUBBLE: &str = "FoxyFaceBubble";
const FOX: &str = "FoxyFaceLane";
const CHAT: &str = "FoxyFacePopup";

struct Tour {
    face: Face,
    rx: Receiver<FaceEvent>,
    dir: String,
    theme: String,
    t0: Instant,
    failures: Vec<String>,
}

impl Tour {
    fn wait(&self, secs: f64) {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while let Ok(ev) = self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            println!("[{:5.1}s]   event: {ev:?}", self.t0.elapsed().as_secs_f64());
        }
    }

    fn say(&self, what: &str, text: &str) {
        println!("[{:5.1}s] {what}", self.t0.elapsed().as_secs_f64());
        self.face.send(FaceCmd::Say(text.into()));
    }

    /// Wait until `text` is typed out (14 ms a character, 1.2 s at most), then a little more.
    fn typed(&self, text: &str) {
        self.wait((text.chars().count() as f64 * 0.014).min(1.2) + 0.35);
    }

    /// The bubble as on screen (`grow`: that many pixels of the screen around it too).
    fn shot(&self, name: &str, grow: i32) {
        let Some(h) = find(BUBBLE) else {
            println!("          (no bubble on screen for {name})");
            self.note(&format!("{name}: no bubble on screen"));
            return;
        };
        let mut r = rect(h);
        if grow > 0 {
            // A little of the screen around, so the tail can be checked against the fox next to it.
            r = RECT { left: r.left - grow, top: r.top - grow, right: r.right + grow, bottom: r.bottom + grow };
        }
        let px = grab(r);
        save(&format!("{}/{}-{name}.bmp", self.dir, self.theme), r.right - r.left, r.bottom - r.top, &px);
    }

    fn check(&mut self, what: &str, ok: bool) {
        println!("          {} {what}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            self.failures.push(what.to_string());
        }
    }

    fn note(&self, what: &str) {
        eprintln!("          note: {what}");
    }
}

fn main() -> anyhow::Result<()> {
    // SAFETY: process-wide DPI awareness, set before any window exists, so screen sizes are physical pixels.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        foxy_face::restore_system_cursors();
        hook(info);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let theme = args.first().cloned().unwrap_or_else(|| "dark".into());
    let dir = args.get(1).cloned().unwrap_or_else(|| ".".into());
    let _ = std::fs::create_dir_all(&dir);
    // SAFETY: before any other thread exists. This process only: the theme, no chat history file, visible to our
    // own screenshots, and no shared cursor (so a task means Foxy drives the real pointer: no clicks on the bubble).
    unsafe {
        std::env::set_var("FOXY_THEME", &theme);
        std::env::set_var("FOXY_CHAT_HISTORY", "off");
        // Its own saved window state, never the user's (HKCU\Software\Foxy\Test\demo).
        std::env::set_var("FOXY_INSTANCE", "demo");
        std::env::set_var("FOXY_SHOW_IN_CAPTURE", "1");
        std::env::set_var("FOXY_SHARED_CURSOR", "0");
    }
    i18n::set(Lang::En);
    let (tx, rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let mut tour = Tour { face: face.clone(), rx, dir, theme, t0: Instant::now(), failures: Vec::new() };

    println!("[{:5.1}s] Enter (right edge)", tour.t0.elapsed().as_secs_f64());
    tour.face.send(FaceCmd::Enter { target: None });
    tour.wait(2.2);

    // Lengths, Markdown and scripts.
    let long = "I looked through your Downloads folder and found three versions of the quarterly report. The newest \
                one, Q4-report-final-v3.xlsx, was saved yesterday at 18:42 and is the one attached to the thread with \
                Sarah. I'll open it, check the totals on the summary sheet against the numbers in her email, and tell \
                you if anything looks off before sending.";
    let cases: [(&str, &str, Lang); 9] = [
        ("01-word", "Done.", Lang::En),
        ("02-sentence", "Opening Outlook and searching for the Q4 report.", Lang::En),
        ("03-markdown", "Run **dir** in `cmd`, then press **Enter**.\n\n## Then\n- check the `Downloads` folder", Lang::En),
        ("04-long", long, Lang::En),
        ("05-arabic", "حسنًا، سأفتح المتصفح وأبحث عن تقرير الربع الرابع ثم أرسله إلى الفريق.", Lang::En),
        (
            "06-arabic-long-ar-ui",
            "وجدت ثلاث نسخ من التقرير الفصلي في مجلد التنزيلات. أحدثها تم حفظه أمس، وهو المرفق في المحادثة مع سارة. سأفتحه وأتحقق من المجاميع في ورقة الملخص مقارنةً بالأرقام في رسالتها، وسأخبرك إذا بدا أي شيء غير صحيح قبل الإرسال، ثم أرسله إلى الفريق كله مع ملاحظة قصيرة.",
            Lang::Ar,
        ),
        ("07-japanese", "ダウンロードフォルダで四半期レポートを三つ見つけました。最新のものを開いて、合計を確認してから送信します。", Lang::En),
        ("08-chinese", "我在下载文件夹里找到了三个版本的季度报告，最新的是昨天保存的。我会打开它，核对汇总表上的数字，然后发送给团队。", Lang::En),
        ("09-japanese-long", "ダウンロードフォルダで四半期レポートを三つ見つけました。最新のものは昨日の十八時四十二分に保存されていて、サラさんとのスレッドに添付されているものです。開いて、概要シートの合計を彼女のメールの数字と照らし合わせ、送信する前に気になる点があればお知らせします。", Lang::En),
    ];
    for (name, text, lang) in cases {
        i18n::set(lang);
        tour.say(name, text);
        tour.typed(text);
        tour.shot(name, 0);
        i18n::set(Lang::En);
    }

    // Grow in and shrink out, mid-way.
    tour.say("clear", "");
    tour.wait(0.4);
    tour.say("10-growing (60 ms in)", "Opening Outlook and searching for the Q4 report.");
    tour.wait(0.06);
    tour.shot("10-growing", 0);
    tour.wait(0.8);
    tour.say("11-shrinking (60 ms out)", "");
    tour.wait(0.06);
    tour.shot("11-shrinking", 0);
    tour.wait(0.4);

    // It goes by itself once read, and leaves nothing on screen.
    let spot = find(FOX).map(rect);
    let before = spot.map(|r| grab(around_fox(r)));
    tour.say("12-auto fade (\"Done.\": 2.5 s to read)", "Done.");
    tour.wait(0.5);
    let shown = find(BUBBLE).map(rect);
    tour.check("the bubble shows", shown.is_some());
    tour.wait(2.5 + 0.14 + 0.5);
    tour.check("it faded out by itself after the reading time", find(BUBBLE).is_none());
    if let (Some(r), Some(before), Some(b)) = (spot, before, shown) {
        // Pixels that changed where the bubble was, against those that changed elsewhere around (the desktop
        // behind may change by itself: a clock, a video).
        let area = around_fox(r);
        let after = grab(area);
        let w = area.right - area.left;
        let (mut inside, mut in_n, mut outside, mut out_n) = (0usize, 0usize, 0usize, 0usize);
        for (i, (p, q)) in before.iter().zip(&after).enumerate() {
            let (x, y) = (area.left + i as i32 % w, area.top + i as i32 / w);
            let changed = (p & 0xFFFFFF) != (q & 0xFFFFFF);
            if x >= b.left && x < b.right && y >= b.top && y < b.bottom {
                in_n += 1;
                inside += changed as usize;
            } else {
                out_n += 1;
                outside += changed as usize;
            }
        }
        let (si, so) = (inside as f64 / in_n.max(1) as f64, outside as f64 / out_n.max(1) as f64);
        println!("          changed since before the bubble: {:.2}% where it was, {:.2}% around it", si * 100.0, so * 100.0);
        tour.check("nothing of the bubble is left on screen", si <= so + 0.01);
    }

    // Clicks: idle, it takes them; during a task where Foxy drives the real pointer, never.
    tour.say("13-click policy", "Click me to dismiss.");
    tour.wait(0.6);
    let clickable = |h: HWND| {
        // SAFETY: plain query on our own window.
        let ex = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) };
        ex & WS_EX_TRANSPARENT.0 as isize == 0
    };
    if let Some(h) = find(BUBBLE) {
        tour.check("idle: the bubble takes clicks", clickable(h));
        tour.face.send(FaceCmd::Busy(true));
        tour.wait(0.35);
        tour.check("busy, Foxy drives the real pointer: click-through", !clickable(h));
        tour.face.send(FaceCmd::Busy(false));
        tour.wait(0.35);
        tour.check("idle again: clickable", clickable(h));
        let r = rect(h);
        click(h, (r.right - r.left) / 2, (r.bottom - r.top) / 2);
        tour.wait(0.5);
        tour.check("a click dismisses it", find(BUBBLE).is_none());
    } else {
        tour.check("the bubble shows", false);
    }

    // "Open chat" on a cut text opens the chat.
    tour.say("14-open chat link", long);
    tour.typed(long);
    if let Some(h) = find(BUBBLE) {
        // SAFETY: plain query on our own window.
        let k = unsafe { GetDpiForWindow(h) }.max(96) as f64 / 96.0;
        let r = rect(h);
        let (x, y) = ((44.0 * k) as i32, r.bottom - r.top - (40.0 * k) as i32);
        tour.shot("14-cut-with-link", 0);
        click(h, x, y);
        tour.wait(0.8);
        tour.check("the link opened the chat", find(CHAT).is_some());
        tour.check("and the bubble went", find(BUBBLE).is_none());
        tour.face.send(FaceCmd::HidePopup);
        tour.wait(0.6);
    }

    // Voice: "Listening…" with the level bars, then the wait.
    println!("[{:5.1}s] 15-listening", tour.t0.elapsed().as_secs_f64());
    tour.face.send(FaceCmd::Mic(foxy_face::Mic::Listening));
    foxy_face::set_mic_level(0.3);
    tour.wait(0.9);
    tour.shot("15-listening", 0);
    tour.face.send(FaceCmd::Mic(foxy_face::Mic::Transcribing));
    tour.wait(0.5);
    tour.shot("16-transcribing", 0);
    tour.face.send(FaceCmd::Mic(foxy_face::Mic::Off));
    foxy_face::set_mic_level(0.0);
    tour.wait(1.2);

    // Every edge: the tail points at the fox. (Once the take is over, Foxy left: bring him back first.)
    tour.face.send(FaceCmd::Enter { target: None });
    tour.wait(2.2);
    // SAFETY: plain queries.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let at = |fx: f64, fy: f64| Rect::new((w as f64 * fx) as i32 - 60, (h as f64 * fy) as i32 - 20, 120, 40);
    for (name, r) in [("17-edge-left", at(0.22, 0.50)), ("18-edge-bottom", at(0.50, 0.55)), ("19-edge-top", at(0.55, 0.36)), ("20-edge-right", at(0.75, 0.45))] {
        println!("[{:5.1}s] {name}", tour.t0.elapsed().as_secs_f64());
        tour.face.send(FaceCmd::Target(r));
        tour.wait(2.8);
        let text = "Over here now, with **two** lines of text so the tail has room.";
        tour.say(name, text);
        tour.typed(text);
        tour.shot(name, 110);
    }

    tour.say("bye", "");
    tour.face.send(FaceCmd::Leave);
    tour.wait(1.2);
    tour.face.send(FaceCmd::Quit);
    tour.wait(0.3);
    let failures = std::mem::take(&mut tour.failures);
    drop(tour);
    face.join();
    if failures.is_empty() {
        println!("done: every check passed");
    } else {
        println!("done: {} check(s) failed: {failures:?}", failures.len());
    }
    Ok(())
}

/// The screen where the bubble shows: to the screen-centre side of the fox (not the fox, who moves).
fn around_fox(fox: RECT) -> RECT {
    RECT { left: fox.left - 420, top: fox.top - 60, right: fox.left, bottom: fox.bottom + 60 }
}

/// A visible top-level window of this process with this class.
fn find(class: &str) -> Option<HWND> {
    struct Want<'a>(&'a str, Option<HWND>);
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the Want below, alive for the whole enumeration; plain queries with valid buffers.
        unsafe {
            let want = &mut *(lp.0 as *mut Want);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let mut buf = [0u16; 128];
            let n = GetClassNameW(h, &mut buf) as usize;
            if pid == std::process::id() && IsWindowVisible(h).as_bool() && String::from_utf16_lossy(&buf[..n]) == want.0 {
                want.1 = Some(h);
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut want = Want(class, None);
    // SAFETY: the callback only touches `want`.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut want as *mut Want as isize));
    }
    want.1
}

fn rect(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: valid out-pointer.
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    r
}

fn lparam(x: i32, y: i32) -> LPARAM {
    LPARAM((((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize)
}

/// A click at window point (x, y): messages to our own window, not input. (No mouse move first: with the real
/// pointer elsewhere, Windows would answer it with a mouse-leave that cancels the press.)
fn click(h: HWND, x: i32, y: i32) {
    // SAFETY: posting to a window of this process (found by `find`).
    unsafe {
        let _ = PostMessageW(Some(h), WM_LBUTTONDOWN, WPARAM(1) /* MK_LBUTTON */, lparam(x, y));
        let _ = PostMessageW(Some(h), WM_LBUTTONUP, WPARAM(0), lparam(x, y));
    }
}

/// What the screen shows in `r` (BGRA, top-down).
fn grab(r: RECT) -> Vec<u32> {
    let (w, h) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
    // SAFETY: a screen DC and a DIB we own, released before returning.
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            return Vec::new();
        };
        let old = SelectObject(dc, bmp.into());
        let _ = BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
        let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        px
    }
}

/// A 32-bit BMP.
fn save(path: &str, w: i32, h: i32, px: &[u32]) {
    let mut f = Vec::with_capacity(54 + px.len() * 4);
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&((54 + px.len() * 4) as u32).to_le_bytes());
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&w.to_le_bytes());
    f.extend_from_slice(&(-h).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0; 24]);
    for p in px {
        f.extend_from_slice(&(p | 0xFF00_0000).to_le_bytes());
    }
    let _ = std::fs::write(path, f);
}
