//! Screen capture (GDI) with the mouse cursor drawn in, downscaling and PNG encoding.

use std::ffi::c_void;

use anyhow::{Context, Result, bail};
use foxy_core::Rect;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
    SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, HICON, ICONINFO,
};

use crate::win::virtual_screen;

/// Captures a region (default: the whole virtual screen) with the mouse cursor drawn in, downscaled so the
/// longest side is at most `max_side` (0 = no limit), as PNG. Returns the PNG bytes and the captured rectangle
/// in screen coordinates (the requested region clipped to the virtual screen).
pub fn screenshot_png(region: Option<Rect>, max_side: u32) -> Result<(Vec<u8>, Rect)> {
    let rect = clip_to_screen(region)?;
    let (w, h) = fit(rect.w, rect.h, max_side);
    let bgra = capture_bgra(rect, w, h, true)?;
    Ok((encode_png(&bgra, w, h)?, rect))
}

/// The pixels of a screen area at full resolution, without the mouse cursor, as top-down BGRA (opaque), and the
/// area actually captured (clipped to the screen). Foxy's own windows are left out, as in every capture.
pub fn capture_pixels(region: Rect) -> Result<(Vec<u8>, Rect)> {
    let rect = clip_to_screen(Some(region))?;
    Ok((capture_bgra(rect, rect.w, rect.h, false)?, rect))
}

/// The region clipped to the virtual screen; an error if nothing is left.
pub(crate) fn clip_to_screen(region: Option<Rect>) -> Result<Rect> {
    let screen = virtual_screen();
    let rect = match region {
        Some(r) => intersect(&r, &screen),
        None => screen,
    };
    if rect.is_empty() {
        bail!("the region {region:?} is outside the screen {screen:?}");
    }
    Ok(rect)
}

/// Intersection of two rectangles (empty if they don't overlap).
pub(crate) fn intersect(a: &Rect, b: &Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// Output size keeping the aspect ratio, with the longest side at most `max_side` (0 = unlimited).
pub(crate) fn fit(w: i32, h: i32, max_side: u32) -> (i32, i32) {
    let longest = w.max(h);
    if max_side == 0 || longest <= max_side as i32 {
        return (w, h);
    }
    let s = max_side as f64 / longest as f64;
    (((w as f64 * s).round() as i32).max(1), ((h as f64 * s).round() as i32).max(1))
}

/// Captures `rect` from the screen, scaled to `out_w` x `out_h`, as top-down BGRA with opaque alpha.
pub(crate) fn capture_bgra(rect: Rect, out_w: i32, out_h: i32, with_cursor: bool) -> Result<Vec<u8>> {
    // Foxy's own windows are hidden from this capture only (the user's screenshots still show them).
    let _shield = foxy_core::capture_shield::raise();
    // SAFETY: every GDI object created here is owned by a guard that releases it, in reverse order, on all
    // paths; sizes passed to GDI match the buffers we allocate.
    unsafe {
        let screen = ScreenDc(GetDC(None));
        if screen.0.is_invalid() {
            bail!("could not open the screen for capture");
        }
        let full = MemBitmap::new(screen.0, rect.w, rect.h)?;
        BitBlt(full.dc.0, 0, 0, rect.w, rect.h, Some(screen.0), rect.x, rect.y, SRCCOPY)
            .context("screen capture (BitBlt) failed")?;
        if with_cursor {
            draw_cursor(full.dc.0, rect);
        }
        let last = if (out_w, out_h) == (rect.w, rect.h) {
            full
        } else {
            let small = MemBitmap::new(screen.0, out_w, out_h)?;
            SetStretchBltMode(small.dc.0, HALFTONE);
            let _ = SetBrushOrgEx(small.dc.0, 0, 0, None);
            if !StretchBlt(small.dc.0, 0, 0, out_w, out_h, Some(full.dc.0), 0, 0, rect.w, rect.h, SRCCOPY).as_bool() {
                bail!("downscaling the screenshot failed");
            }
            small
        };
        last.read_bgra(screen.0)
    }
}

/// Draws the current mouse cursor into `dc`, whose origin is `origin`'s top-left on screen.
///
/// # Safety
/// `dc` must be a valid memory DC.
unsafe fn draw_cursor(dc: HDC, origin: Rect) {
    // SAFETY: CURSORINFO/ICONINFO are valid out structs; the bitmaps GetIconInfo returns are ours to delete.
    unsafe {
        let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 || ci.hCursor.is_invalid() {
            return;
        }
        let icon = HICON(ci.hCursor.0);
        let mut ii = ICONINFO::default();
        let (hx, hy) = if GetIconInfo(icon, &mut ii).is_ok() {
            for bmp in [ii.hbmMask, ii.hbmColor] {
                if !bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                }
            }
            (ii.xHotspot as i32, ii.yHotspot as i32)
        } else {
            (0, 0)
        };
        let x = ci.ptScreenPos.x - origin.x - hx;
        let y = ci.ptScreenPos.y - origin.y - hy;
        let _ = DrawIconEx(dc, x, y, icon, 0, 0, 0, None, DI_NORMAL);
    }
}

/// Encodes top-down BGRA pixels as an RGB PNG (fast compression: screenshots are sent right away).
pub(crate) fn encode_png(bgra: &[u8], w: i32, h: i32) -> Result<Vec<u8>> {
    let rgb: Vec<u8> = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
    let mut out = Vec::with_capacity(rgb.len() / 4);
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().context("PNG header")?;
        writer.write_image_data(&rgb).context("PNG data")?;
        writer.finish().context("PNG finish")?;
    }
    Ok(out)
}

struct ScreenDc(HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: the DC came from GetDC(None).
        unsafe { ReleaseDC(None, self.0) };
    }
}

struct MemDc(HDC);

impl Drop for MemDc {
    fn drop(&mut self) {
        // SAFETY: the DC came from CreateCompatibleDC.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// A bitmap selected into its own memory DC.
struct MemBitmap {
    dc: MemDc,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

impl MemBitmap {
    /// # Safety
    /// `screen` must be a valid DC.
    unsafe fn new(screen: HDC, w: i32, h: i32) -> Result<MemBitmap> {
        // SAFETY: creates GDI objects that the returned value (or the early-return path) releases.
        unsafe {
            let dc = MemDc(CreateCompatibleDC(Some(screen)));
            if dc.0.is_invalid() {
                bail!("could not create a memory DC");
            }
            let bmp = CreateCompatibleBitmap(screen, w, h);
            if bmp.is_invalid() {
                bail!("could not create a {w}x{h} bitmap");
            }
            let old = SelectObject(dc.0, HGDIOBJ(bmp.0));
            Ok(MemBitmap { dc, bmp, old, w, h })
        }
    }

    /// Reads the pixels as top-down BGRA with alpha forced to 255.
    ///
    /// # Safety
    /// `screen` must be a valid DC.
    unsafe fn read_bgra(self, screen: HDC) -> Result<Vec<u8>> {
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.w,
                biHeight: -self.h, // negative: top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; self.w as usize * self.h as usize * 4];
        // SAFETY: the bitmap is deselected first (GetDIBits requires it); buf holds w*h 32-bit pixels.
        let lines = unsafe {
            SelectObject(self.dc.0, self.old);
            GetDIBits(
                screen,
                self.bmp,
                0,
                self.h as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        if lines != self.h {
            bail!("reading the captured pixels failed");
        }
        for px in buf.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok(buf)
    }
}

impl Drop for MemBitmap {
    fn drop(&mut self) {
        // SAFETY: restoring the original object (harmless if already restored) and deleting our bitmap.
        unsafe {
            SelectObject(self.dc.0, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_and_limit() {
        assert_eq!(fit(3840, 2160, 1280), (1280, 720));
        assert_eq!(fit(1000, 2000, 500), (250, 500));
        assert_eq!(fit(800, 600, 1280), (800, 600));
        assert_eq!(fit(800, 600, 0), (800, 600));
        assert_eq!(fit(5000, 1, 100), (100, 1));
    }

    #[test]
    fn intersect_clips() {
        let s = Rect::new(0, 0, 100, 100);
        assert_eq!(intersect(&Rect::new(-10, 50, 30, 80), &s), Rect::new(0, 50, 20, 50));
        assert!(intersect(&Rect::new(200, 0, 10, 10), &s).is_empty());
    }

    #[test]
    fn png_roundtrip_header() {
        let bgra = vec![0u8, 0, 255, 255, 0, 255, 0, 255];
        let png = encode_png(&bgra, 2, 1).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn captures_a_small_region() {
        let (png, rect) = screenshot_png(Some(Rect::new(0, 0, 64, 48)), 32).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert!(rect.w > 0 && rect.h > 0);
    }
}
