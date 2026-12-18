//! Tiny software renderer for the layered windows: anti-aliased rounded rectangles, soft shadows and
//! image compositing on premultiplied BGRA buffers.

use crate::assets::Image;

/// Premultiplied `0xAARRGGBB` from straight `0xRRGGBB` and an alpha 0..=1.
pub fn premul(rgb: u32, a: f32) -> u32 {
    let a8 = (a.clamp(0.0, 1.0) * 255.0).round() as u32;
    let ch = |s: u32| (((rgb >> s) & 0xFF) * a8 + 127) / 255;
    (a8 << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// `src` over `dst`, both premultiplied, with `src` scaled by `k` (0..=256).
#[inline]
pub fn over(dst: u32, src: u32, k: u32) -> u32 {
    let sa = ((src >> 24) * k) >> 8;
    if sa == 0 {
        return dst;
    }
    let inv = 255 - sa;
    let mix = |s: u32| {
        let sc = (((src >> s) & 0xFF) * k) >> 8;
        let dc = (dst >> s) & 0xFF;
        (sc + (dc * inv + 127) / 255).min(255)
    };
    (mix(24).min(255) << 24) | (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

#[cfg(test)]
/// Linear blend of two premultiplied pixels: `a*(1-t) + b*t`, t in 0..=256.
#[inline]
pub fn lerp_px(a: u32, b: u32, t: u32) -> u32 {
    let it = 256 - t;
    let ch = |s: u32| ((((a >> s) & 0xFF) * it + ((b >> s) & 0xFF) * t) >> 8) & 0xFF;
    (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// A rectangle in float pixels.
#[derive(Clone, Copy, Debug)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
}

/// Coverage (0..=1) of a rounded box at pixel (px, py), anti-aliased over one pixel.
pub fn round_rect_coverage(r: &RectF, radius: f32, px: f32, py: f32) -> f32 {
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let qx = (px + 0.5 - cx).abs() - (r.w / 2.0 - rad);
    let qy = (py + 0.5 - cy).abs() - (r.h / 2.0 - rad);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let d = outside + qx.max(qy).min(0.0) - rad;
    (0.5 - d).clamp(0.0, 1.0)
}

/// Fill a rounded rectangle with a straight `0xRRGGBB` colour at opacity `alpha`, composited over `buf`.
pub fn fill_round_rect(buf: &mut [u32], bw: i32, bh: i32, r: RectF, radius: f32, rgb: u32, alpha: f32) {
    let x0 = (r.x.floor() as i32).max(0);
    let y0 = (r.y.floor() as i32).max(0);
    let x1 = ((r.x + r.w).ceil() as i32).min(bw);
    let y1 = ((r.y + r.h).ceil() as i32).min(bh);
    for y in y0..y1 {
        for x in x0..x1 {
            let c = round_rect_coverage(&r, radius, x as f32, y as f32) * alpha;
            if c > 0.0 {
                let i = (y * bw + x) as usize;
                buf[i] = over(buf[i], premul(rgb, c), 256);
            }
        }
    }
}

/// A soft drop shadow under a rounded rectangle (CSS `box-shadow: 0 dy blur color`).
#[allow(clippy::too_many_arguments)]
pub fn shadow(buf: &mut [u32], bw: i32, bh: i32, r: RectF, radius: f32, dy: f32, blur: f32, rgb: u32, alpha: f32) {
    let (w, h) = (bw as usize, bh as usize);
    let shifted = RectF::new(r.x, r.y + dy, r.w, r.h);
    let mut mask: Vec<f32> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| round_rect_coverage(&shifted, radius, x as f32, y as f32))
        .collect();
    // Three box blurs approximate a Gaussian with sigma = blur / 2.
    let sigma = (blur / 2.0).max(0.5);
    let box_r = (((12.0 * sigma * sigma / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    for _ in 0..3 {
        box_blur(&mut mask, w, h, box_r);
    }
    for (i, m) in mask.iter().enumerate() {
        if *m > 0.002 {
            buf[i] = over(buf[i], premul(rgb, m * alpha), 256);
        }
    }
}

fn box_blur(m: &mut [f32], w: usize, h: usize, r: usize) {
    let mut tmp = vec![0f32; m.len()];
    let n = (2 * r + 1) as f32;
    for y in 0..h {
        let row = &m[y * w..(y + 1) * w];
        let mut acc: f32 = (0..=r).map(|i| row[i.min(w - 1)]).sum::<f32>() + row[0] * r as f32;
        for x in 0..w {
            tmp[y * w + x] = acc / n;
            let add = row[(x + r + 1).min(w - 1)];
            let sub = row[x.saturating_sub(r)];
            acc += add - sub;
        }
    }
    for x in 0..w {
        let col = |y: usize| tmp[y.min(h - 1) * w + x];
        let mut acc: f32 = (0..=r).map(col).sum::<f32>() + col(0) * r as f32;
        for y in 0..h {
            m[y * w + x] = acc / n;
            acc += col(y + r + 1) - col(y.saturating_sub(r));
        }
    }
}

/// Composite `img` at (x, y) over `buf` with opacity `k` (0..=256), clipped to the buffer.
pub fn blit(buf: &mut [u32], bw: i32, bh: i32, img: &Image, x: i32, y: i32, k: u32) {
    if k == 0 {
        return;
    }
    let sx0 = (-x).max(0);
    let sy0 = (-y).max(0);
    let sx1 = img.w.min(bw - x);
    let sy1 = img.h.min(bh - y);
    for sy in sy0..sy1 {
        let drow = ((sy + y) * bw) as usize;
        let srow = (sy * img.w) as usize;
        for sx in sx0..sx1 {
            let s = img.px[srow + sx as usize];
            if s >> 24 != 0 {
                let d = drow + (sx + x) as usize;
                buf[d] = over(buf[d], s, k);
            }
        }
    }
}

/// Copy `img` at (x, y) into `buf` (no blending), clipped.
pub fn copy(buf: &mut [u32], bw: i32, bh: i32, img: &Image, x: i32, y: i32) {
    let sx0 = (-x).max(0);
    let sx1 = img.w.min(bw - x);
    if sx1 <= sx0 {
        return;
    }
    for sy in (-y).max(0)..img.h.min(bh - y) {
        let d = ((sy + y) * bw + sx0 + x) as usize;
        let s = (sy * img.w + sx0) as usize;
        let n = (sx1 - sx0) as usize;
        buf[d..d + n].copy_from_slice(&img.px[s..s + n]);
    }
}

/// Fill a polygon (any winding, even-odd) with a straight colour, 4×4 supersampled.
pub fn fill_polygon(buf: &mut [u32], bw: i32, bh: i32, pts: &[(f32, f32)], rgb: u32, alpha: f32) {
    if pts.len() < 3 {
        return;
    }
    let inside = |x: f32, y: f32| {
        let mut c = false;
        let n = pts.len();
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + n - 1) % n]);
            if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                c = !c;
            }
        }
        c
    };
    let x0 = (pts.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor() as i32).max(0);
    let x1 = (pts.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil() as i32).min(bw);
    let y0 = (pts.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor() as i32).max(0);
    let y1 = (pts.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as i32).min(bh);
    for y in y0..y1 {
        for x in x0..x1 {
            let mut hits = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0) {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let i = (y * bw + x) as usize;
                buf[i] = over(buf[i], premul(rgb, alpha * hits as f32 / 16.0), 256);
            }
        }
    }
}

/// Stroke a line segment with round caps (anti-aliased).
#[allow(clippy::too_many_arguments)]
pub fn stroke_line(buf: &mut [u32], bw: i32, bh: i32, a: (f32, f32), b: (f32, f32), width: f32, rgb: u32, alpha: f32) {
    let r = width / 2.0;
    let x0 = ((a.0.min(b.0) - r - 1.0).floor() as i32).max(0);
    let x1 = ((a.0.max(b.0) + r + 1.0).ceil() as i32).min(bw);
    let y0 = ((a.1.min(b.1) - r - 1.0).floor() as i32).max(0);
    let y1 = ((a.1.max(b.1) + r + 1.0).ceil() as i32).min(bh);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = (dx * dx + dy * dy).max(1e-6);
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0);
            let d = ((px - a.0 - t * dx).powi(2) + (py - a.1 - t * dy).powi(2)).sqrt();
            let c = (r + 0.5 - d).clamp(0.0, 1.0) * alpha;
            if c > 0.0 {
                let i = (y * bw + x) as usize;
                buf[i] = over(buf[i], premul(rgb, c), 256);
            }
        }
    }
}

/// Fill a circle (anti-aliased).
#[allow(clippy::too_many_arguments)]
pub fn fill_circle(buf: &mut [u32], bw: i32, bh: i32, cx: f32, cy: f32, radius: f32, rgb: u32, alpha: f32) {
    let r = RectF::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
    fill_round_rect(buf, bw, bh, r, radius, rgb, alpha);
}

/// A 1-px (or `width`) rounded outline: the ring between `r` and `r` inset by `width`.
#[allow(clippy::too_many_arguments)]
pub fn stroke_round_rect(buf: &mut [u32], bw: i32, bh: i32, r: RectF, radius: f32, width: f32, rgb: u32, alpha: f32) {
    let x0 = (r.x.floor() as i32).max(0);
    let y0 = (r.y.floor() as i32).max(0);
    let x1 = ((r.x + r.w).ceil() as i32).min(bw);
    let y1 = ((r.y + r.h).ceil() as i32).min(bh);
    let inner = RectF::new(r.x + width, r.y + width, r.w - 2.0 * width, r.h - 2.0 * width);
    for y in y0..y1 {
        for x in x0..x1 {
            let outer = round_rect_coverage(&r, radius, x as f32, y as f32);
            let inn = round_rect_coverage(&inner, (radius - width).max(0.0), x as f32, y as f32);
            let c = (outer - inn).max(0.0) * alpha;
            if c > 0.0 {
                let i = (y * bw + x) as usize;
                buf[i] = over(buf[i], premul(rgb, c), 256);
            }
        }
    }
}

/// Fill the whole buffer with an opaque colour.
pub fn clear(buf: &mut [u32], rgb: u32) {
    buf.fill(0xFF00_0000 | rgb);
}

/// Make the whole buffer fully transparent.
pub fn clear_transparent(buf: &mut [u32]) {
    buf.fill(0);
}

/// An anti-aliased circle outline of `width` px.
#[allow(clippy::too_many_arguments)]
pub fn stroke_circle(buf: &mut [u32], bw: i32, bh: i32, cx: f32, cy: f32, radius: f32, width: f32, rgb: u32, alpha: f32) {
    let r = RectF::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
    stroke_round_rect(buf, bw, bh, r, radius, width, rgb, alpha);
}

#[allow(clippy::too_many_arguments)]
/// Fill an axis-aligned rectangle with an opaque colour (clipped).
pub fn fill_rect(buf: &mut [u32], bw: i32, bh: i32, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
    for yy in y.max(0)..(y + h).min(bh) {
        let row = (yy * bw) as usize;
        for xx in x.max(0)..(x + w).min(bw) {
            buf[row + xx as usize] = 0xFF00_0000 | rgb;
        }
    }
}

/// Multiply an image by a circular mask (for round avatars).
pub fn circle_mask(img: &mut Image) {
    let r = img.w.min(img.h) as f32 / 2.0;
    let rect = RectF::new(0.0, 0.0, img.w as f32, img.h as f32);
    for y in 0..img.h {
        for x in 0..img.w {
            let c = round_rect_coverage(&rect, r, x as f32, y as f32);
            let i = (y * img.w + x) as usize;
            let k = (c * 256.0) as u32;
            let p = img.px[i];
            let ch = |s: u32| ((((p >> s) & 0xFF) * k) >> 8) << s;
            img.px[i] = ch(24) | ch(16) | ch(8) | ch(0);
        }
    }
}

/// `src` scaled by `k` about the point `pivot` into `dst` (both `w`×`h`, premultiplied), bilinear; what falls
/// outside `src` is transparent. For the bubble's grow-in and shrink-out.
pub fn scale_about(dst: &mut [u32], src: &[u32], w: i32, h: i32, k: f32, pivot: (f32, f32)) {
    let inv = 1.0 / k.max(0.01);
    let px = |x: i32, y: i32| if x < 0 || y < 0 || x >= w || y >= h { 0 } else { src[(y * w + x) as usize] };
    for y in 0..h {
        let sy = pivot.1 + (y as f32 + 0.5 - pivot.1) * inv - 0.5;
        let (y0, fy) = (sy.floor() as i32, ((sy - sy.floor()) * 256.0) as u32);
        for x in 0..w {
            let sx = pivot.0 + (x as f32 + 0.5 - pivot.0) * inv - 0.5;
            let (x0, fx) = (sx.floor() as i32, ((sx - sx.floor()) * 256.0) as u32);
            let (a, b, c, d) = (px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1));
            let (wa, wb, wc, wd) = ((256 - fx) * (256 - fy), fx * (256 - fy), (256 - fx) * fy, fx * fy);
            let ch = |s: u32| {
                let v = ((a >> s) & 0xFF) * wa + ((b >> s) & 0xFF) * wb + ((c >> s) & 0xFF) * wc + ((d >> s) & 0xFF) * wd;
                ((v + 32768) >> 16).min(255) << s
            };
            dst[(y * w + x) as usize] = ch(24) | ch(16) | ch(8) | ch(0);
        }
    }
}

/// GDI text drawing wipes the alpha byte. Put alpha back from `saved` (taken before the text was drawn),
/// for pixels inside opaque areas only, so text drawn on opaque backgrounds stays crisp.
pub fn restore_alpha(buf: &mut [u32], saved: &[u32]) {
    for (p, s) in buf.iter_mut().zip(saved) {
        let a = s >> 24;
        if a == 255 {
            *p = (*p & 0x00FF_FFFF) | 0xFF00_0000;
        } else if *p != *s {
            *p = *s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_and_lerp() {
        assert_eq!(over(0, 0xFF11_2233, 256), 0xFF11_2233);
        assert_eq!(over(0xFF00_0000, 0, 256), 0xFF00_0000);
        let half = over(0, 0xFFFF_FFFF, 128);
        assert!((half >> 24) >= 126 && (half >> 24) <= 128);
        assert_eq!(lerp_px(0xFF00_0000, 0xFFFF_FFFF, 0), 0xFF00_0000);
        assert_eq!(lerp_px(0, 0xFFFF_FFFF, 256), 0xFFFF_FFFF);
    }

    #[test]
    fn rounded_rect_is_solid_inside_and_soft_at_corners() {
        let r = RectF::new(0.0, 0.0, 40.0, 20.0);
        assert_eq!(round_rect_coverage(&r, 8.0, 20.0, 10.0), 1.0);
        assert_eq!(round_rect_coverage(&r, 8.0, 0.0, 0.0), 0.0);
        let edge = round_rect_coverage(&r, 8.0, 20.0, 19.5);
        assert!(edge > 0.0 && edge <= 1.0);
    }

    #[test]
    fn scaling_keeps_the_pivot_and_shrinks_around_it() {
        let (w, h) = (20, 10);
        let src: Vec<u32> = (0..w * h).map(|i| 0xFF00_0000 | i as u32).collect();
        let mut dst = vec![0; src.len()];
        scale_about(&mut dst, &src, w, h, 1.0, (0.0, 0.0));
        assert_eq!(dst, src, "scale 1 is a copy");
        let white = vec![0xFFFF_FFFFu32; (w * h) as usize];
        scale_about(&mut dst, &white, w, h, 0.5, (10.0, 5.0));
        assert_eq!(dst[(5 * w + 10) as usize], 0xFFFF_FFFF, "the middle stays");
        assert_eq!(dst[0], 0, "the corners are left empty");
        assert_eq!(dst[(w * h - 1) as usize], 0);
    }

    #[test]
    fn premul_scales_channels() {
        assert_eq!(premul(0xFFFFFF, 1.0), 0xFFFF_FFFF);
        assert_eq!(premul(0xFFFFFF, 0.0), 0);
        assert_eq!(premul(0xFF0000, 0.5) >> 24, 128);
    }
}
