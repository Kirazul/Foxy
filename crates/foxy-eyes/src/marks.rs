//! Set-of-marks screenshots: each listed element gets a coloured box and its id, so a vision model can point at
//! "#12" instead of guessing pixel coordinates (the grounding trick of SoM prompting, OmniParser and UFO²).
//!
//! Labels are drawn after downscaling, with a built-in 3×5 digit font scaled ×2, so they stay readable at any
//! screen size and need no font library.

use anyhow::Result;
use foxy_core::Rect;

use crate::capture::{capture_bgra, clip_to_screen, encode_png, fit};

/// Box colours (B, G, R), picked for contrast with each other and with typical UIs.
const COLORS: [[u8; 3]; 8] = [
    [75, 25, 230],   // red
    [200, 130, 0],   // blue
    [75, 180, 60],   // green
    [48, 130, 245],  // orange
    [180, 30, 145],  // purple
    [128, 128, 0],   // teal
    [230, 50, 240],  // magenta
    [40, 110, 170],  // brown
];
/// 3×5 bitmaps of the digits 0-9, one row per 3 bits (most significant bit left).
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];
/// Font scale, glyph advance and label padding, in output pixels.
const SCALE: i32 = 2;
const ADVANCE: i32 = 4 * SCALE;
const PAD: i32 = 2;
const LABEL_H: i32 = 5 * SCALE + 2 * PAD;

/// A BGRA image being drawn on.
struct Canvas<'a> {
    px: &'a mut [u8],
    w: i32,
    h: i32,
}

impl Canvas<'_> {
    fn fill(&mut self, r: Rect, bgr: [u8; 3]) {
        let (x0, y0) = (r.x.max(0), r.y.max(0));
        let (x1, y1) = ((r.x + r.w).min(self.w), (r.y + r.h).min(self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * self.w + x) * 4) as usize;
                self.px[i..i + 3].copy_from_slice(&bgr);
            }
        }
    }

    /// A 2-pixel outline just inside `r`.
    fn outline(&mut self, r: Rect, bgr: [u8; 3]) {
        let t = 2.min(r.w).min(r.h);
        self.fill(Rect::new(r.x, r.y, r.w, t), bgr);
        self.fill(Rect::new(r.x, r.y + r.h - t, r.w, t), bgr);
        self.fill(Rect::new(r.x, r.y, t, r.h), bgr);
        self.fill(Rect::new(r.x + r.w - t, r.y, t, r.h), bgr);
    }

    /// White digits of `id` on a `bgr` background at `at`.
    fn label(&mut self, at: Rect, id: u32, bgr: [u8; 3]) {
        self.fill(at, bgr);
        for (i, d) in id.to_string().bytes().enumerate() {
            let glyph = DIGITS[(d - b'0') as usize];
            let gx = at.x + PAD + i as i32 * ADVANCE;
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..3 {
                    if bits & (0b100 >> col) != 0 {
                        let r = Rect::new(gx + col * SCALE, at.y + PAD + row as i32 * SCALE, SCALE, SCALE);
                        self.fill(r, [255, 255, 255]);
                    }
                }
            }
        }
    }
}

/// Size of the label for `id`.
fn label_size(id: u32) -> (i32, i32) {
    let digits = id.to_string().len() as i32;
    (digits * ADVANCE - SCALE + 2 * PAD, LABEL_H)
}

/// Where the label of a box goes: above its top-left corner, else inside it, else below; the first spot that
/// fits in the image and doesn't cover a label already placed.
fn place_label(b: Rect, size: (i32, i32), img: (i32, i32), taken: &[Rect]) -> Rect {
    let (lw, lh) = size;
    let spots = [
        Rect::new(b.x, b.y - lh, lw, lh),
        Rect::new(b.x, b.y, lw, lh),
        Rect::new(b.x + b.w - lw, b.y + b.h - lh, lw, lh),
        Rect::new(b.x, b.y + b.h, lw, lh),
    ];
    let inside = |r: &Rect| r.x >= 0 && r.y >= 0 && r.x + r.w <= img.0 && r.y + r.h <= img.1;
    spots
        .iter()
        .copied()
        .find(|r| inside(r) && !taken.iter().any(|t| t.intersects(r)))
        .or_else(|| spots.iter().copied().find(inside))
        .unwrap_or(spots[1])
}

/// Draws a box and id label for each mark (rectangles in image pixels) onto top-down BGRA pixels.
pub(crate) fn draw_marks(px: &mut [u8], w: i32, h: i32, marks: &[(u32, Rect)]) {
    let mut canvas = Canvas { px, w, h };
    let mut taken: Vec<Rect> = Vec::with_capacity(marks.len());
    for (i, &(id, r)) in marks.iter().enumerate() {
        let color = COLORS[i % COLORS.len()];
        canvas.outline(r, color);
        let at = place_label(r, label_size(id), (w, h), &taken);
        canvas.label(at, id, color);
        taken.push(at);
    }
}

/// Maps a screen rectangle into the image of `captured` scaled to `out` pixels; None when it falls outside.
pub(crate) fn to_image(r: Rect, captured: Rect, out: (i32, i32)) -> Option<Rect> {
    let sx = out.0 as f64 / captured.w.max(1) as f64;
    let sy = out.1 as f64 / captured.h.max(1) as f64;
    let x0 = (((r.x - captured.x) as f64) * sx).round() as i32;
    let y0 = (((r.y - captured.y) as f64) * sy).round() as i32;
    let x1 = (((r.x + r.w - captured.x) as f64) * sx).round() as i32;
    let y1 = (((r.y + r.h - captured.y) as f64) * sy).round() as i32;
    let (cx0, cy0, cx1, cy1) = (x0.max(0), y0.max(0), x1.min(out.0), y1.min(out.1));
    (cx1 - cx0 >= 2 && cy1 - cy0 >= 2).then(|| Rect::new(cx0, cy0, cx1 - cx0, cy1 - cy0))
}

/// Like [`crate::screenshot_png`], with a numbered box drawn around each `(id, screen rectangle)` in `marks`.
/// Marks outside the captured region are skipped. Returns the PNG and the captured rectangle.
pub fn screenshot_marked_png(region: Option<Rect>, max_side: u32, marks: &[(u32, Rect)]) -> Result<(Vec<u8>, Rect)> {
    let rect = clip_to_screen(region)?;
    let (w, h) = fit(rect.w, rect.h, max_side);
    let mut bgra = capture_bgra(rect, w, h, true)?;
    let mapped: Vec<(u32, Rect)> = marks.iter().filter_map(|&(id, r)| Some((id, to_image(r, rect, (w, h))?))).collect();
    draw_marks(&mut bgra, w, h, &mapped);
    Ok((encode_png(&bgra, w, h)?, rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(buf: &[u8], w: i32, x: i32, y: i32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2]]
    }

    #[test]
    fn boxes_and_labels_are_drawn() {
        let (w, h) = (100, 60);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        draw_marks(&mut buf, w, h, &[(7, Rect::new(20, 30, 40, 20))]);
        assert_eq!(px(&buf, w, 20, 40), COLORS[0], "left edge of the box");
        assert_eq!(px(&buf, w, 59, 40), COLORS[0], "right edge");
        assert_eq!(px(&buf, w, 40, 40), [0, 0, 0], "the inside stays visible");
        // The label sits above the box: its background, and white pixels for the "7" (top row is full).
        assert_eq!(px(&buf, w, 20, 30 - LABEL_H), COLORS[0]);
        assert_eq!(px(&buf, w, 20 + PAD, 30 - LABEL_H + PAD), [255, 255, 255]);
    }

    #[test]
    fn labels_avoid_each_other_and_the_edges() {
        let img = (200, 100);
        let size = label_size(12);
        let first = place_label(Rect::new(10, 0, 50, 30), size, img, &[]);
        assert_eq!((first.x, first.y), (10, 0), "no room above the top edge: inside");
        let second = place_label(Rect::new(10, 0, 50, 30), size, img, &[first]);
        assert!(!second.intersects(&first));
        assert_eq!(label_size(5).0 + ADVANCE * 2, label_size(512).0);
    }

    #[test]
    fn screen_rects_map_into_the_scaled_image() {
        let captured = Rect::new(100, 100, 2000, 1000);
        assert_eq!(to_image(Rect::new(100, 100, 200, 100), captured, (1000, 500)), Some(Rect::new(0, 0, 100, 50)));
        assert_eq!(to_image(Rect::new(2050, 1050, 100, 100), captured, (1000, 500)), Some(Rect::new(975, 475, 25, 25)));
        assert_eq!(to_image(Rect::new(0, 0, 50, 50), captured, (1000, 500)), None, "outside the region");
    }

    #[test]
    fn marks_a_real_capture() {
        let marks = [(3, Rect::new(4, 4, 30, 20))];
        let (png, rect) = screenshot_marked_png(Some(Rect::new(0, 0, 64, 48)), 0, &marks).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert!(rect.w > 0 && rect.h > 0);
    }
}
