//! Text in pixels via the built-in Windows.Media.Ocr engine.

use std::cell::RefCell;

use anyhow::{Context, Result, anyhow};
use foxy_core::Rect;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

use crate::capture::{capture_bgra, clip_to_screen};
use crate::com::ensure_com;
use crate::win::target_window;

/// One line of recognised text.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    pub text: String,
    /// Bounds of the line in screen coordinates (physical pixels).
    pub rect: Rect,
}

thread_local! {
    static ENGINE: RefCell<Option<OcrEngine>> = const { RefCell::new(None) };
}

/// Reads the text in a region (default: the target window) with the user's OCR languages.
///
/// Blocks until recognition finishes: call it from a worker thread, never from an STA UI thread. Regions
/// larger than the engine's limit (~2600 px) are downscaled and the coordinates mapped back.
pub fn ocr(region: Option<Rect>) -> Result<Vec<OcrLine>> {
    ensure_com();
    let region = region.or_else(|| target_window().map(|w| w.rect));
    let rect = clip_to_screen(region)?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(2600).max(1);
    let scale = scale_for(rect.w, rect.h, max);
    let w = ((rect.w as f64 * scale).floor() as i32).max(1);
    let h = ((rect.h as f64 * scale).floor() as i32).max(1);
    let bgra = capture_bgra(rect, w, h, false)?;

    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w, h)
        .context("could not hand the image to the OCR engine")?;

    let engine = engine()?;
    let result = engine.RecognizeAsync(&bitmap)?.join().context("text recognition failed")?;
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let text = line.Text()?.to_string_lossy();
        let mut bounds: Option<(f32, f32, f32, f32)> = None;
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            let (x0, y0, x1, y1) = (r.X, r.Y, r.X + r.Width, r.Y + r.Height);
            bounds = Some(match bounds {
                None => (x0, y0, x1, y1),
                Some((a, b, c, d)) => (a.min(x0), b.min(y0), c.max(x1), d.max(y1)),
            });
        }
        if let Some(b) = bounds {
            lines.push(OcrLine { text, rect: to_screen(b, scale, &rect) });
        }
    }
    Ok(lines)
}

/// The per-thread OCR engine for the user's profile languages.
fn engine() -> Result<OcrEngine> {
    ENGINE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(e) = slot.as_ref() {
            return Ok(e.clone());
        }
        let e = OcrEngine::TryCreateFromUserProfileLanguages()
            .map_err(|_| anyhow!("no OCR language is installed for the user's languages"))?;
        *slot = Some(e.clone());
        Ok(e)
    })
}

/// Scale factor (<= 1) that brings the longest side under the engine limit.
pub(crate) fn scale_for(w: i32, h: i32, max_dim: u32) -> f64 {
    let longest = w.max(h).max(1) as f64;
    (max_dim as f64 / longest).min(1.0)
}

/// Maps a box in the (possibly downscaled) image back to screen coordinates.
pub(crate) fn to_screen((x0, y0, x1, y1): (f32, f32, f32, f32), scale: f64, origin: &Rect) -> Rect {
    let m = |v: f32| (v as f64 / scale).round() as i32;
    let (sx0, sy0, sx1, sy1) = (m(x0), m(y0), m(x1), m(y1));
    Rect::new(origin.x + sx0, origin.y + sy0, (sx1 - sx0).max(1), (sy1 - sy0).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_only_shrinks() {
        assert_eq!(scale_for(1000, 800, 2600), 1.0);
        assert!((scale_for(5200, 1000, 2600) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn maps_back_to_screen() {
        let origin = Rect::new(100, 200, 5200, 1000);
        let r = to_screen((10.0, 20.0, 60.0, 30.0), 0.5, &origin);
        assert_eq!(r, Rect::new(120, 240, 100, 20));
        let r = to_screen((10.0, 20.0, 60.0, 30.0), 1.0, &origin);
        assert_eq!(r, Rect::new(110, 220, 50, 10));
    }
}
