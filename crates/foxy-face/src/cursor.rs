//! Foxy's orange cursor (`brand/foxy/cursor.svg`), drawn procedurally at the screen's DPI.
//!
//! While Foxy works, a click-through overlay window shows where he is acting: a crisp orange arrow and a small name
//! tag saying what he is doing ("Foxy · Clicking Send"), with a brief, subtle ring on each of his clicks. No halo,
//! no glow. The user's own pointer is never changed:
//! - with the shared cursor (`FOXY_SHARED_CURSOR`, the default) the overlay draws Foxy's own arrow at his own
//!   position (`foxy_core::ghost`), gliding from target to target while the user's pointer stays theirs;
//! - without it Foxy moves the real pointer, and the overlay only adds the name tag next to it.
//!
//! The overlay is excluded from screen capture (unless `FOXY_SHOW_IN_CAPTURE=1`) so Foxy's own screenshots stay
//! clean. Older versions swapped the system pointer shapes; the user's scheme is reloaded once per install in case
//! such a version was killed mid-task (see [`reload_legacy_cursor_scheme_once`]).

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HICON, ICONINFO, SPI_SETCURSORS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

pub use overlay::Standalone;

use crate::assets::Image;

static SKIN_ON: AtomicBool = AtomicBool::new(false);

/// The arrowhead in the 32-unit design box: tip, right wing, notch, bottom wing.
const SHAPE: [(f32, f32); 4] = [(3.0, 3.0), (27.0, 12.8), (16.4, 16.6), (12.8, 27.0)];
const HOTSPOT: f32 = 3.0;
const RIM: f32 = 1.8;
/// The highlight stroke along the left edge.
const SHINE: ((f32, f32), (f32, f32)) = ((5.6, 6.2), (10.4, 18.6));
const STOPS: [(f32, u32); 3] = [(0.0, 0xFFC06A), (0.45, 0xFF8A1F), (1.0, 0xF05A00)];

fn seg_dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

fn inside(p: (f32, f32)) -> bool {
    let mut c = false;
    let n = SHAPE.len();
    for i in 0..n {
        let (a, b) = (SHAPE[i], SHAPE[(i + n - 1) % n]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            c = !c;
        }
    }
    c
}

fn gradient(t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    let i = STOPS.iter().position(|s| s.0 >= t).unwrap_or(STOPS.len() - 1).max(1);
    let ((t0, c0), (t1, c1)) = (STOPS[i - 1], STOPS[i]);
    let f = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
    let ch = |c: u32, s: u32| ((c >> s) & 0xFF) as f32;
    [0, 8, 16].map(|s| ch(c0, s) + (ch(c1, s) - ch(c0, s)) * f)
}

/// Shape colour at a design-space point: (premultiplied B, G, R, A in 0..=255 floats).
fn sample(p: (f32, f32)) -> [f32; 4] {
    let edge = (0..SHAPE.len()).map(|i| seg_dist(p, SHAPE[i], SHAPE[(i + 1) % SHAPE.len()])).fold(f32::MAX, f32::min);
    let mut c = if edge <= RIM / 2.0 {
        [255.0, 255.0, 255.0, 255.0]
    } else if inside(p) {
        // objectBoundingBox diagonal gradient: t = (u + v) / 2 over the 3..27 box.
        let g = gradient(((p.0 - 3.0) / 24.0 + (p.1 - 3.0) / 24.0) / 2.0);
        [g[0], g[1], g[2], 255.0]
    } else {
        return [0.0; 4];
    };
    if seg_dist(p, SHINE.0, SHINE.1) <= 0.6 {
        let k = 0.8;
        let hl = [0xC4 as f32, 0xE6 as f32, 255.0];
        for i in 0..3 {
            c[i] = c[i] * (1.0 - k) + hl[i] * k;
        }
    }
    c
}

/// Render the cursor at `size`×`size` pixels (premultiplied), 4×4 supersampled, with its soft shadow.
pub fn render(size: i32) -> Image {
    let size = size.max(16);
    let unit = 32.0 / size as f32;
    let n = (size * size) as usize;
    let mut shape = vec![[0f32; 4]; n];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let p = ((x as f32 + (sx as f32 + 0.5) / 4.0) * unit, (y as f32 + (sy as f32 + 0.5) / 4.0) * unit);
                    let s = sample(p);
                    for c in 0..4 {
                        acc[c] += s[c] / 16.0;
                    }
                }
            }
            shape[(y * size + x) as usize] = acc;
        }
    }
    // Shadow: the shape's alpha moved 1.2 units down, Gaussian-blurred (sigma 1.2 units), #1A0D04 at 55%.
    let dy = (1.2 / unit).round() as i32;
    let mut mask = vec![0f32; n];
    for y in 0..size {
        for x in 0..size {
            let src_y = y - dy;
            if src_y >= 0 {
                mask[(y * size + x) as usize] = shape[(src_y * size + x) as usize][3] / 255.0;
            }
        }
    }
    gaussian(&mut mask, size as usize, 1.2 / unit);
    let mut img = Image::new(size, size);
    for i in 0..n {
        let sa = mask[i] * 0.55;
        let shadow = [0x04 as f32 * sa, 0x0D as f32 * sa, 0x1A as f32 * sa, 255.0 * sa];
        let s = shape[i];
        let k = 1.0 - s[3] / 255.0;
        let px: Vec<u32> = (0..4).map(|c| (s[c] + shadow[c] * k).round().clamp(0.0, 255.0) as u32).collect();
        img.px[i] = (px[3] << 24) | (px[2].min(px[3]) << 16) | (px[1].min(px[3]) << 8) | px[0].min(px[3]);
    }
    img
}

fn gaussian(m: &mut [f32], size: usize, sigma: f32) {
    let r = (sigma * 3.0).ceil() as i32;
    let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = k.iter().sum();
    let k: Vec<f32> = k.iter().map(|v| v / sum).collect();
    let mut tmp = vec![0f32; m.len()];
    let at = |v: i32| v.clamp(0, size as i32 - 1) as usize;
    for y in 0..size {
        for x in 0..size {
            tmp[y * size + x] = (-r..=r).map(|i| m[y * size + at(x as i32 + i)] * k[(i + r) as usize]).sum();
        }
    }
    for y in 0..size {
        for x in 0..size {
            m[y * size + x] = (-r..=r)
                .map(|i| {
                    let yy = y as i32 + i;
                    if yy < 0 || yy >= size as i32 { 0.0 } else { tmp[yy as usize * size + x] * k[(i + r) as usize] }
                })
                .sum();
        }
    }
}

/// Build an icon or cursor from a premultiplied image. Cursors take a hotspot in pixels.
pub fn make_icon(img: &Image, hotspot: Option<(u32, u32)>) -> Option<HICON> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img.w,
            biHeight: -img.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the DIB holds w*h u32s; both bitmaps are freed after CreateIconIndirect copied them.
    unsafe {
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(color.into());
            return None;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, (img.w * img.h) as usize);
        // Icons want straight (not premultiplied) alpha.
        for (d, &p) in dst.iter_mut().zip(&img.px) {
            let a = p >> 24;
            *d = if a == 0 {
                0
            } else {
                let un = |s: u32| ((((p >> s) & 0xFF) * 255 + a / 2) / a).min(255);
                (a << 24) | (un(16) << 16) | (un(8) << 8) | un(0)
            };
        }
        let mask_bits = vec![0u8; (((img.w + 15) / 16 * 2) * img.h) as usize];
        let mask = CreateBitmap(img.w, img.h, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let info = ICONINFO {
            fIcon: hotspot.is_none().into(),
            xHotspot: hotspot.map_or(0, |h| h.0),
            yHotspot: hotspot.map_or(0, |h| h.1),
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// Show Foxy's cursor overlay (call on the UI thread). Returns false if it could not be created.
pub fn apply_skin() -> bool {
    let ok = overlay::show();
    SKIN_ON.store(ok, Ordering::SeqCst);
    ok
}

/// What Foxy is doing, for the cursor's name tag (call on the UI thread). Steps arrive as "· Clicking Send…".
pub fn on_log(line: &str) {
    if let Some(step) = line.trim().strip_prefix('·') {
        overlay::set_label(step.trim().trim_end_matches(['…', '.']).trim());
    }
}

/// Foxy's cursor overlay on its own thread, for hosts without Foxy's UI (the command line). Hidden and gone on drop.
pub fn standalone() -> Option<Standalone> {
    crate::ink::start();
    overlay::Standalone::start()
}

/// Hide Foxy's overlay. Safe to call from any thread and at any time (Foxy calls it on exit and from the panic
/// hook). Foxy never changes the user's pointer shapes, so nothing else needs undoing.
pub fn restore_system_cursors() {
    SKIN_ON.store(false, Ordering::SeqCst);
    overlay::hide_from_any_thread();
}

/// Older versions swapped the system pointer shapes and could die with Foxy's cursor applied. Reloading the user's
/// scheme (SPI_SETCURSORS) repaints every pointer, so it is done once per install, the first time this version
/// starts, and never again: a marker file in Foxy's data folder remembers it.
pub(crate) fn reload_legacy_cursor_scheme_once() {
    let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Foxy")) else { return };
    let marker = dir.join("cursor-scheme-restored");
    if marker.exists() {
        return;
    }
    // SAFETY: SPI_SETCURSORS with no data reloads the system cursors from the user's scheme.
    let _ = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    let _ = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&marker, b"1"));
}

/// The overlay window that draws Foxy's cursor over the real one.
mod overlay {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::time::Instant;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DispatchMessageW, GetMessageW, HWND_TOPMOST, KillTimer, MSG, PostThreadMessageW, SW_HIDE,
        SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer, SetWindowPos,
        ShowWindowAsync, TranslateMessage, WM_QUIT, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    use crate::assets::Image;
    use crate::gfx::RectF;
    use crate::{gfx, text, theme, ui, win};

    const TIMER: usize = 7;
    /// About 60 frames a second (Windows rounds timers to its tick, ~15.6 ms, at worst).
    const FRAME_MS: u32 = 8;
    /// Foxy's click ring: brief and light.
    const RIPPLE_MS: f32 = 150.0;

    struct Overlay {
        hwnd: HWND,
        dpi: u32,
        /// Canvas size (square); the arrow's hotspot sits at `hot` inside it.
        size: i32,
        hot: i32,
        arrow: Image,
        /// The arrow's tip inside `arrow`, in pixels.
        tip: i32,
        /// Foxy's own pointer (shared cursor): draw the arrow at his position. Else follow the real pointer.
        ghost: bool,
        /// Shown on screen (with the shared cursor it hides while Foxy's pointer has no position).
        visible: bool,
        last: (i32, i32),
        ripple: Option<Instant>,
        presses: u32,
        frames: u32,
        /// Opacity of the whole overlay: Foxy's pointer fades in and out (`foxy_core::ghost`).
        alpha: u8,
        /// The name tag: "Foxy" or "Foxy · <current step>".
        label: String,
        font: Option<win::Font>,
        /// Where the pointer's hotspot is in the window's bitmap (it moves when the tag flips side).
        anchor: (i32, i32),
        /// The tag is left of (x) / above (y) the pointer, near a monitor's right / bottom edge.
        flip: (bool, bool),
        /// The tag's width as last drawn.
        tag_w: i32,
    }

    thread_local! {
        static STATE: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    }
    static HWND_ANY: AtomicIsize = AtomicIsize::new(0);

    fn create() -> Option<Overlay> {
        let cls = ui::register_class("FoxyFaceCursor", Some(proc_));
        let hwnd = ui::create(
            &cls,
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            WS_POPUP,
        )
        .ok()?;
        win::exclude_from_capture(hwnd);
        win::dwm_plain(hwnd);
        HWND_ANY.store(hwnd.0 as isize, Ordering::SeqCst);
        let mut o = Overlay {
            hwnd,
            dpi: 0,
            size: 0,
            hot: 0,
            arrow: Image::new(1, 1),
            tip: 0,
            ghost: false,
            visible: false,
            last: (i32::MIN, i32::MIN),
            ripple: None,
            presses: 0,
            frames: 0,
            alpha: 255,
            label: String::new(),
            font: None,
            anchor: (0, 0),
            flip: (false, false),
            tag_w: 0,
        };
        o.fit_dpi(win::cursor_pos());
        Some(o)
    }

    impl Overlay {
        /// Sizes the arrow and the tag for the monitor under `at` (each monitor may have its own scale).
        fn fit_dpi(&mut self, at: (i32, i32)) {
            let dpi = win::Monitor::of_point(at.0, at.1).dpi;
            if dpi == self.dpi {
                return;
            }
            self.dpi = dpi;
            self.font = Some(win::Font::ui(12.0, 600, dpi));
            let arrow = win::scale(30.0, dpi);
            self.arrow = super::render(arrow);
            self.tip = (super::HOTSPOT * arrow as f32 / 32.0).round() as i32;
            // Room for the click ring around the hotspot.
            self.hot = win::scale(26.0, dpi);
            self.size = self.hot + arrow + win::scale(6.0, dpi);
        }

        /// Whether the name tag goes left of / above the pointer at `at`, so it stays on its monitor near the
        /// right and bottom edges.
        fn flips_at(&self, at: (i32, i32)) -> (bool, bool) {
            let p = |d: f64| win::scale(d, self.dpi);
            let work = win::Monitor::of_point(at.0, at.1).work;
            super::tag_flip(at, (p(13.0) + self.tag_w.max(p(60.0)), p(19.0) + p(22.0)), (work.x + work.w, work.y + work.h))
        }

        fn draw(&mut self) {
            self.fit_dpi(self.last);
            self.flip = self.flips_at(self.last);
            let (flip_x, flip_y) = self.flip;
            // Room for the name tag on the side it goes.
            let p = |d: f64| win::scale(d, self.dpi);
            let Some(mut dib) = win::Dib::new(self.size + p(280.0), self.size + p(40.0)) else { return };
            let (w, h) = (dib.w, dib.h);
            // Where the pointer's hotspot sits in the bitmap.
            let tail = self.size - self.hot;
            let hx = if flip_x { w - tail } else { self.hot };
            let hy = if flip_y { h - tail } else { self.hot };
            self.anchor = (hx, hy);
            let (cx, cy) = (hx as f32, hy as f32);
            {
                let px = dib.px();
                gfx::clear_transparent(px);
                if let Some(t) = self.ripple {
                    let k = (t.elapsed().as_millis() as f32 / RIPPLE_MS).min(1.0);
                    let rr = win::scale(4.0, self.dpi) as f32 + win::scale(10.0, self.dpi) as f32 * k;
                    gfx::stroke_circle(px, w, h, cx, cy, rr, win::scale(1.5, self.dpi) as f32, theme::ACCENT, 0.55 * (1.0 - k));
                }
                if self.ghost {
                    // Foxy's own arrow, its tip on his position (the user's pointer is drawn by Windows as usual).
                    gfx::blit(px, w, h, &self.arrow, hx - self.tip, hy - self.tip, 255);
                }
            }
            // The name tag, below-right of the arrow (left / above near the monitor's edges): an opaque orange
            // pill with white text.
            if let Some(font) = self.font.as_ref() {
                let label = if self.label.is_empty() {
                    "Foxy".to_string()
                } else {
                    format!("Foxy · {}", foxy_core::clip(&self.label, 38))
                };
                let tw = {
                    let _sel = text::Select::font(dib.dc, font.0);
                    text::width(dib.dc, &label)
                };
                let ph = p(22.0);
                let room = if flip_x { hx - p(6.0) - 1 } else { w - (hx + p(13.0)) - 1 };
                let pw = (tw + 2 * p(9.0)).min(room).max(1);
                self.tag_w = pw;
                let x = if flip_x { hx - p(6.0) - pw } else { hx + p(13.0) };
                let y = if flip_y { hy - p(8.0) - ph } else { hy + p(19.0) };
                {
                    let px = dib.px();
                    let r = RectF::new(x as f32, y as f32, pw as f32, ph as f32);
                    gfx::shadow(px, w, h, r, ph as f32 / 2.0, p(1.5) as f32, p(4.0) as f32, 0x1A0D04, 0.35);
                    gfx::fill_round_rect(px, w, h, r, ph as f32 / 2.0, theme::ACCENT, 1.0);
                }
                let saved = dib.px().to_vec();
                let rc = windows::Win32::Foundation::RECT { left: x + p(9.0), top: y, right: x + pw - p(9.0), bottom: y + ph };
                use windows::Win32::Graphics::Gdi::{DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER};
                text::draw_line(dib.dc, font.0, &label, rc, theme::ON_ACCENT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                gfx::restore_alpha(dib.px(), &saved);
            }
            let (x, y) = self.last;
            dib.present(self.hwnd, x - hx, y - hy, self.alpha);
        }

        /// Show or hide the window (it hides while Foxy's own pointer has no position).
        fn set_visible(&mut self, on: bool) {
            if on == self.visible {
                return;
            }
            self.visible = on;
            let flag = if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
            // SAFETY: our own window.
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | flag);
            }
        }

        /// Where to draw, whether a click just happened, and the opacity: Foxy's own pointer, or the real one.
        fn position(&mut self) -> Option<((i32, i32), bool, u8)> {
            if self.ghost {
                let f = foxy_core::ghost::frame()?;
                let pressed = f.presses != self.presses;
                self.presses = f.presses;
                return Some(((f.x, f.y), pressed, f.alpha));
            }
            // The real pointer: no ring, since a click there may be the user's own.
            Some((win::cursor_pos(), false, 255))
        }

        fn tick(&mut self) {
            let Some(((x, y), pressed, alpha)) = self.position() else {
                self.set_visible(false);
                return;
            };
            if alpha != self.alpha {
                // Fading in or out: redraw at the new opacity.
                self.alpha = alpha;
                self.last = (x, y);
                self.draw();
            }
            if pressed {
                self.ripple = Some(Instant::now());
            }
            if !self.visible {
                self.last = (x, y);
                self.draw();
                self.set_visible(true);
            }
            let rippling = self.ripple.is_some_and(|t| t.elapsed().as_millis() as f32 <= RIPPLE_MS);
            if !rippling && self.ripple.is_some() {
                self.ripple = None;
                self.last = (x, y);
                self.draw();
                return;
            }
            if rippling {
                self.last = (x, y);
                self.draw();
            } else if (x, y) != self.last && (self.flips_at((x, y)) != self.flip || win::Monitor::of_point(x, y).dpi != self.dpi) {
                // Near a monitor's edge the tag changes side; on another monitor the scale changes: redraw.
                self.last = (x, y);
                self.draw();
            } else if (x, y) != self.last {
                self.last = (x, y);
                let (hx, hy) = self.anchor;
                // SAFETY: moving our own window; stay above other topmost windows now and then.
                unsafe {
                    let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x - hx, y - hy, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            self.frames = self.frames.wrapping_add(1);
            if self.frames.is_multiple_of(60) {
                // SAFETY: re-assert topmost order (other topmost windows may have come up).
                unsafe {
                    let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE);
                }
            }
        }
    }

    /// Update the name tag (UI thread); redraws at once when the cursor is showing.
    pub fn set_label(step: &str) {
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut()
                && let Some(o) = s.as_mut()
                && o.label != step
            {
                o.label = step.to_string();
                if HWND_ANY.load(Ordering::SeqCst) != 0 {
                    o.draw();
                }
            }
        });
    }

    pub fn show() -> bool {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.is_none() {
                *s = create();
            }
            let Some(o) = s.as_mut() else { return false };
            o.fit_dpi(foxy_core::ghost::frame().map_or_else(win::cursor_pos, |f| (f.x, f.y)));
            o.ghost = foxy_core::ghost::enabled();
            o.presses = foxy_core::ghost::frame().map_or(0, |f| f.presses);
            o.ripple = None;
            o.label.clear();
            // Shown by the first tick that has a position (at once for the real pointer).
            o.visible = true;
            o.set_visible(false);
            // SAFETY: our own window and timer.
            unsafe {
                SetTimer(Some(o.hwnd), TIMER, FRAME_MS, None);
            }
            true
        })
    }

    /// Hide from any thread: ShowWindowAsync never waits on the UI thread.
    pub fn hide_from_any_thread() {
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut()
                && let Some(o) = s.as_mut()
            {
                o.visible = false;
            }
        });
        let raw = HWND_ANY.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            // SAFETY: an async show request on our own window; harmless if it is gone.
            unsafe {
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
                let _ = KillTimer(Some(hwnd), TIMER);
            }
        }
    }

    /// The overlay on a thread of its own (see [`super::standalone`]).
    pub struct Standalone {
        thread: u32,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Standalone {
        pub fn start() -> Option<Standalone> {
            let (tx, rx) = std::sync::mpsc::channel();
            let handle = std::thread::Builder::new()
                .name("foxy-cursor".into())
                .spawn(move || {
                    // SAFETY: plain query of this thread's id.
                    let id = unsafe { GetCurrentThreadId() };
                    let _ = tx.send(show().then_some(id));
                    let mut msg = MSG::default();
                    // SAFETY: standard message loop on this thread; ends on WM_QUIT.
                    unsafe {
                        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    hide_from_any_thread();
                })
                .ok()?;
            match rx.recv() {
                Ok(Some(thread)) => Some(Standalone { thread, handle: Some(handle) }),
                _ => None,
            }
        }
    }

    impl Drop for Standalone {
        fn drop(&mut self) {
            // SAFETY: asks our own thread to leave its message loop.
            let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_TIMER && wp.0 == TIMER {
            STATE.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut()
                    && let Some(o) = s.as_mut()
                {
                    o.tick();
                }
            });
            return LRESULT(0);
        }
        // SAFETY: default handling.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

/// Whether Foxy's cursor is currently applied.
pub fn skin_on() -> bool {
    SKIN_ON.load(Ordering::SeqCst)
}

/// Whether the name tag (reaching `reach` = (right, down) past the pointer at `at`) must go left / above to stay
/// inside the monitor's work area that ends at `end` = (right, bottom).
fn tag_flip(at: (i32, i32), reach: (i32, i32), end: (i32, i32)) -> (bool, bool) {
    (at.0 + reach.0 > end.0, at.1 + reach.1 > end.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_tag_flips_near_the_right_and_bottom_edges() {
        let end = (1920, 1040);
        assert_eq!(tag_flip((500, 500), (200, 40), end), (false, false));
        assert_eq!(tag_flip((1800, 500), (200, 40), end), (true, false), "near the right edge it goes left");
        assert_eq!(tag_flip((500, 1020), (200, 40), end), (false, true), "near the taskbar it goes above");
        assert_eq!(tag_flip((1900, 1030), (200, 40), end), (true, true));
    }

    #[test]
    fn cursor_has_orange_body_white_rim_and_clear_corner() {
        let img = render(32);
        let at = |x: i32, y: i32| img.px[(y * 32 + x) as usize];
        // Inside the body (centroid-ish): opaque orange.
        let body = at(13, 13);
        assert_eq!(body >> 24, 255);
        let (r, g, b) = ((body >> 16) & 0xFF, (body >> 8) & 0xFF, body & 0xFF);
        assert!(r > 220 && g > 90 && g < 200 && b < 90, "body {body:08X}");
        // The far corner is empty.
        assert_eq!(at(30, 2) >> 24, 0);
        // The tip has the white rim.
        let tip = at(3, 3);
        assert!(tip >> 24 > 100 && (tip & 0xFF) > 150, "tip {tip:08X}");
    }

    #[test]
    fn scales_with_dpi() {
        assert_eq!(render(48).w, 48);
    }
}
