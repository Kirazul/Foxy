//! Finished pictures: an SVG the model wrote, rasterized locally (resvg, pure Rust) and pasted through the
//! clipboard into Paint, Word, a chat box or whatever takes images. The fast alternative to drawing stroke by
//! stroke ([`crate::stroke`]).

use anyhow::{Context, Result, anyhow, bail};
use resvg::{tiny_skia, usvg};

/// Largest side of a rendered picture, in pixels.
pub const MAX_SIDE: u32 = 4096;

/// A rendered picture: straight (not premultiplied) RGBA, top row first.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    /// The same picture as PNG (with transparency), for apps that take the "PNG" clipboard format.
    pub png: Vec<u8>,
}

/// Renders `svg` so it fits in `max_w` x `max_h` pixels (its own size when both are 0), keeping its aspect.
/// Text in the SVG is not drawn (no fonts are bundled): use paths for lettering.
pub fn render_svg(svg: &str, max_w: u32, max_h: u32) -> Result<Picture> {
    render_svg_with(svg, max_w, max_h, false)
}

/// [`render_svg`], with `crisp` edges (no anti-aliasing: every pixel takes one shape's colour, as a paint app's
/// pencil and bucket leave it).
pub fn render_svg_with(svg: &str, max_w: u32, max_h: u32, crisp: bool) -> Result<Picture> {
    let mut opts = usvg::Options::default();
    if crisp {
        opts.shape_rendering = usvg::ShapeRendering::CrispEdges;
    }
    let tree = usvg::Tree::from_str(svg, &opts, &usvg::Resolvers::default()).map_err(|e| anyhow!("the SVG is not valid: {e}"))?;
    let size = tree.size();
    let (sw, sh) = (size.width() as f64, size.height() as f64);
    if !(sw > 0.0 && sh > 0.0) {
        bail!("the SVG has no size: give it width and height or a viewBox");
    }
    let (bw, bh) = match (max_w, max_h) {
        (0, 0) => (sw, sh),
        (0, h) => (sw * h as f64 / sh, h as f64),
        (w, 0) => (w as f64, sh * w as f64 / sw),
        (w, h) => (w as f64, h as f64),
    };
    let scale = (bw / sw).min(bh / sh).min(MAX_SIDE as f64 / sw.max(sh));
    let (w, h) = (((sw * scale).round() as u32).max(1), ((sh * scale).round() as u32).max(1));
    let mut pixmap = tiny_skia::Pixmap::new(w, h).context("could not allocate the picture")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale as f32, scale as f32), &mut pixmap.as_mut());
    let png = pixmap.encode_png().map_err(|e| anyhow!("PNG encoding failed: {e}"))?;
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Ok(Picture { w, h, rgba, png })
}

impl Picture {
    /// A 32-bit bottom-up DIB (BITMAPINFOHEADER + pixels) composited onto `background`, for `CF_DIB`: apps such
    /// as Paint ignore alpha, so transparent parts would turn black otherwise.
    pub fn dib(&self, background: (u8, u8, u8)) -> Vec<u8> {
        let (w, h) = (self.w as usize, self.h as usize);
        let mut out = Vec::with_capacity(40 + w * h * 4);
        let le32 = |v: u32| v.to_le_bytes();
        out.extend(le32(40)); // biSize
        out.extend((w as i32).to_le_bytes()); // biWidth
        out.extend((h as i32).to_le_bytes()); // biHeight > 0: bottom-up
        out.extend(1u16.to_le_bytes()); // biPlanes
        out.extend(32u16.to_le_bytes()); // biBitCount
        out.extend(le32(0)); // BI_RGB
        out.extend(le32((w * h * 4) as u32)); // biSizeImage
        out.extend(le32(2835)); // 72 dpi
        out.extend(le32(2835));
        out.extend(le32(0));
        out.extend(le32(0));
        let bg = [background.2 as u32, background.1 as u32, background.0 as u32];
        for y in (0..h).rev() {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let a = self.rgba[i + 3] as u32;
                let px = [self.rgba[i + 2] as u32, self.rgba[i + 1] as u32, self.rgba[i] as u32];
                for c in 0..3 {
                    out.push(((px[c] * a + bg[c] * (255 - a) + 127) / 255) as u8);
                }
                out.push(255);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100">
        <rect x="50" y="40" width="100" height="60" fill="#c33"/>
        <circle cx="180" cy="20" r="15" fill="gold"/></svg>"##;

    #[test]
    fn renders_to_the_requested_box_keeping_aspect() {
        let p = render_svg(HOUSE, 400, 400).unwrap();
        assert_eq!((p.w, p.h), (400, 200));
        assert_eq!(p.rgba.len(), 400 * 200 * 4);
        // Inside the red rectangle, and outside everything (transparent).
        let at = |x: u32, y: u32| &p.rgba[((y * p.w + x) * 4) as usize..((y * p.w + x) * 4 + 4) as usize];
        assert_eq!(at(200, 150), &[0xcc, 0x33, 0x33, 255]);
        assert_eq!(at(10, 10)[3], 0);
        assert!(p.png.starts_with(b"\x89PNG"));
        assert_eq!(render_svg(HOUSE, 0, 0).unwrap().w, 200, "its own size");
    }

    #[test]
    fn dib_is_bottom_up_and_composited_on_white() {
        let p = render_svg(HOUSE, 200, 100).unwrap();
        let dib = p.dib((255, 255, 255));
        assert_eq!(dib.len(), 40 + 200 * 100 * 4);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 100, "positive height: bottom-up");
        // The first stored row is the bottom one: x=100 there is in the red rectangle (BGR order).
        assert_eq!(&dib[40 + 100 * 4..40 + 100 * 4 + 4], &[0x33, 0x33, 0xcc, 255]);
        // Transparent pixels became white.
        assert_eq!(&dib[40..44], &[255, 255, 255, 255]);
    }

    #[test]
    fn bad_svgs_are_explained() {
        assert!(render_svg("<svg", 10, 10).unwrap_err().to_string().contains("not valid"));
    }
}
