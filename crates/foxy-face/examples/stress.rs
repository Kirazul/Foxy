//! Probe: are Foxy's windows ever visible but empty? Run with
//! `cargo run -p foxy-face --example stress -- <out-dir>`.

use std::time::{Duration, Instant};

use foxy_face::{Face, FaceCmd};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::BOOL;

#[derive(Debug, Clone)]
struct Win {
    hwnd: isize,
    class: String,
    rect: RECT,
}

fn ours() -> Vec<Win> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<Win>) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == std::process::id() && unsafe { IsWindowVisible(h) }.as_bool() {
            let mut buf = [0u16; 128];
            let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
            let mut r = RECT::default();
            let _ = unsafe { GetWindowRect(h, &mut r) };
            out.push(Win { hwnd: h.0 as isize, class: String::from_utf16_lossy(&buf[..n]), rect: r });
        }
        BOOL(1)
    }
    let mut v: Vec<Win> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn grab(r: RECT) -> (i32, i32, Vec<u32>) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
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
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(dc, bmp.into());
        let _ = BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY);
        let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        (w, h, px)
    }
}

fn save_bmp(path: &str, w: i32, h: i32, px: &[u32]) {
    let mut f = Vec::new();
    let size = 54 + px.len() * 4;
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&(size as u32).to_le_bytes());
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&w.to_le_bytes());
    f.extend_from_slice(&(-h).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0; 24]);
    for p in px {
        f.extend_from_slice(&p.to_le_bytes());
    }
    let _ = std::fs::write(path, f);
}

/// Share of pixels (inside a margin) that are one of the theme surfaces.
fn surface_share(w: i32, h: i32, px: &[u32], colors: &[u32]) -> f64 {
    let m = 6;
    let (mut hit, mut all) = (0usize, 0usize);
    for y in m..h - m {
        for x in m..w - m {
            let p = px[(y * w + x) as usize] & 0xFFFFFF;
            all += 1;
            if colors.iter().any(|&c| {
                let d = |s: u32| (((p >> s) & 0xFF) as i32 - ((c >> s) & 0xFF) as i32).abs();
                d(0) <= 3 && d(8) <= 3 && d(16) <= 3
            }) {
                hit += 1;
            }
        }
    }
    hit as f64 / all.max(1) as f64
}

fn report(out: &str, tag: &str) {
    let all = ours();
    println!("{tag:>28}  visible: {:?}", all.iter().map(|w| w.class.as_str()).collect::<Vec<_>>());
    for w in all {
        if w.class == "FoxyFaceMain" {
            continue;
        }
        let (ww, hh, px) = grab(w.rect);
        if ww <= 12 || hh <= 12 {
            continue;
        }
        let share = surface_share(ww, hh, &px, &[0x262624, 0x30302E]);
        println!("{tag:>28}  {:<22} {:>5}x{:<5} surface={:.2}  hwnd={:#x}", w.class, ww, hh, share, w.hwnd);
        save_bmp(&format!("{out}/{tag}-{}.bmp", w.class), ww, hh, &px);
    }
}

fn shield_storm(n: usize) {
    for _ in 0..n {
        let s = foxy_core::capture_shield::raise();
        std::thread::sleep(Duration::from_millis(40));
        drop(s);
        std::thread::sleep(Duration::from_millis(60));
    }
}

fn main() -> anyhow::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        std::env::set_var("FOXY_THEME", "dark");
    }
    foxy_face::no_input_injection();
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let (tx, _rx) = std::sync::mpsc::channel();
    let face = Face::start(tx)?;
    let t0 = Instant::now();
    let pause = |ms| std::thread::sleep(Duration::from_millis(ms));

    for line in ["you: open notepad", "foxy: On it.", "· Opening Notepad", "✓ Done"] {
        face.send(FaceCmd::Log(line.into()));
    }
    face.send(FaceCmd::ShowChat);
    pause(700);
    report(&out, "chat-idle");
    face.send(FaceCmd::Busy(true));
    pause(500);
    report(&out, "chat-busy");
    shield_storm(5);
    pause(400);
    report(&out, "chat-busy-after-shield");
    face.send(FaceCmd::Busy(false));
    pause(400);
    report(&out, "chat-idle-after-busy");
    shield_storm(5);
    pause(400);
    report(&out, "chat-idle-after-shield");

    face.send(FaceCmd::HidePopup);
    pause(300);
    face.send(FaceCmd::ShowPopup);
    pause(600);
    report(&out, "bar");
    shield_storm(5);
    pause(400);
    report(&out, "bar-after-shield");
    face.send(FaceCmd::Busy(true));
    pause(300);
    shield_storm(5);
    pause(400);
    report(&out, "bar-busy-after-shield");
    face.send(FaceCmd::Busy(false));

    println!("done in {:.1}s", t0.elapsed().as_secs_f64());
    face.send(FaceCmd::Quit);
    face.join();
    Ok(())
}
