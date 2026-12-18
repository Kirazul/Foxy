//! The embedded pose art: decoding, high-quality scaling and the per-edge orientation, with caches.
//!
//! Images are premultiplied BGRA (`0xAARRGGBB` per pixel, B first in memory), ready for
//! `UpdateLayeredWindow`.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};

use foxy_core::Pose;

/// The art sheets are ~560 px tall; every pose shares this pixel scale.
pub const SHEET_HEIGHT: u32 = 560;

/// Which set of drawings: cut flush on the right, or flush on the bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Art {
    Right,
    Bottom,
}

/// One embedded pose file (index into [`FILES`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PoseFile(usize);

macro_rules! poses {
    ($($name:literal),* $(,)?) => {
        [$(($name, include_bytes!(concat!("../assets/poses/", $name, ".webp")) as &[u8])),*]
    };
}

/// All embedded poses (name, lossless WebP bytes).
static FILES: [(&str, &[u8]); 17] = poses![
    "right-peek", "right-think", "right-type", "right-ask", "right-happy", "right-puzzled", "right-shh", "right-bye",
    "bottom-peek", "bottom-curious", "bottom-think", "bottom-type", "bottom-ask", "bottom-happy", "bottom-puzzled",
    "bottom-shh", "bottom-bye",
];

/// The pose file for a mood in an art set. The right set has no "curious"; it uses "peek".
pub fn pose_file(art: Art, pose: Pose) -> PoseFile {
    let right = |i: usize| PoseFile(i);
    let bottom = |i: usize| PoseFile(8 + i);
    match (art, pose) {
        (Art::Right, Pose::Peek | Pose::Curious) => right(0),
        (Art::Right, Pose::Think) => right(1),
        (Art::Right, Pose::Type) => right(2),
        (Art::Right, Pose::Ask) => right(3),
        (Art::Right, Pose::Happy) => right(4),
        (Art::Right, Pose::Puzzled) => right(5),
        (Art::Right, Pose::Shh) => right(6),
        (Art::Right, Pose::Bye) => right(7),
        (Art::Bottom, Pose::Peek) => bottom(0),
        (Art::Bottom, Pose::Curious) => bottom(1),
        (Art::Bottom, Pose::Think) => bottom(2),
        (Art::Bottom, Pose::Type) => bottom(3),
        (Art::Bottom, Pose::Ask) => bottom(4),
        (Art::Bottom, Pose::Happy) => bottom(5),
        (Art::Bottom, Pose::Puzzled) => bottom(6),
        (Art::Bottom, Pose::Shh) => bottom(7),
        (Art::Bottom, Pose::Bye) => bottom(8),
    }
}

/// A premultiplied BGRA image.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Image {
    pub fn new(w: i32, h: i32) -> Image {
        Image { w: w.max(0), h: h.max(0), px: vec![0; (w.max(0) * h.max(0)) as usize] }
    }

    /// Mirror left-right.
    pub fn mirrored(&self) -> Image {
        let mut out = self.clone();
        for row in out.px.chunks_mut(self.w.max(1) as usize) {
            row.reverse();
        }
        out
    }

    /// Turn 180°.
    pub fn rotated_180(&self) -> Image {
        let mut out = self.clone();
        out.px.reverse();
        out
    }
}

/// Size of a pose file without decoding the pixels.
pub fn dims(file: PoseFile) -> (u32, u32) {
    static DIMS: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    DIMS.get_or_init(|| {
        FILES
            .iter()
            .map(|(_, bytes)| image_webp::WebPDecoder::new(Cursor::new(*bytes)).map(|d| d.dimensions()).unwrap_or((1, 1)))
            .collect()
    })[file.0]
}

/// Decode a WebP into a premultiplied image.
pub fn decode_webp(bytes: &[u8]) -> Option<Image> {
    let mut dec = image_webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
    let (w, h) = dec.dimensions();
    let alpha = dec.has_alpha();
    let mut buf = vec![0u8; dec.output_buffer_size()?];
    dec.read_image(&mut buf).ok()?;
    let n = if alpha { 4 } else { 3 };
    let px = buf
        .chunks_exact(n)
        .map(|p| {
            let a = if alpha { p[3] as u32 } else { 255 };
            let pm = |c: u8| (c as u32 * a + 127) / 255;
            (a << 24) | (pm(p[0]) << 16) | (pm(p[1]) << 8) | pm(p[2])
        })
        .collect();
    Some(Image { w: w as i32, h: h as i32, px })
}

/// The decoded full-size source of a pose (decoded once per process, thread-safe).
pub fn source(file: PoseFile) -> Option<Arc<Image>> {
    static SOURCES: [OnceLock<Option<Arc<Image>>>; 17] = [const { OnceLock::new() }; 17];
    SOURCES[file.0].get_or_init(|| decode_webp(FILES[file.0].1).map(Arc::new)).clone()
}

/// Decode every pose on a background thread so the first entrance never waits on the decoder.
pub fn warm_up() {
    let _ = std::thread::Builder::new().name("foxy-face-decode".into()).spawn(|| {
        for i in 0..FILES.len() {
            let _ = source(PoseFile(i));
        }
    });
}

/// How a pose is turned for its edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Orient {
    Normal,
    Mirror,
    Rot180,
}

type SpriteKey = (PoseFile, Orient, i32, i32);

fn cache() -> &'static Mutex<HashMap<SpriteKey, Arc<Image>>> {
    static CACHE: OnceLock<Mutex<HashMap<SpriteKey, Arc<Image>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A pose scaled to `w`×`h` and oriented, cached per (file, orientation, size).
pub fn sprite(file: PoseFile, orient: Orient, w: i32, h: i32) -> Option<Arc<Image>> {
    let key = (file, orient, w, h);
    if let Some(hit) = cache().lock().ok().and_then(|c| c.get(&key).cloned()) {
        return Some(hit);
    }
    let src = source(file)?;
    let scaled = resample(&src, w, h);
    let img = Arc::new(match orient {
        Orient::Normal => scaled,
        Orient::Mirror => scaled.mirrored(),
        Orient::Rot180 => scaled.rotated_180(),
    });
    if let Ok(mut c) = cache().lock() {
        // One monitor size needs at most 2 sets x 9 poses; drop everything when the screen changes.
        if c.len() > 40 {
            c.clear();
        }
        c.insert(key, img.clone());
    }
    Some(img)
}

/// Scale a set of sprites on a background thread, so pose changes on the UI thread are cache hits.
pub fn prepare(jobs: Vec<(PoseFile, Orient, i32, i32)>) {
    let _ = std::thread::Builder::new().name("foxy-face-scale".into()).spawn(move || {
        for (f, o, w, h) in jobs {
            let _ = sprite(f, o, w, h);
        }
    });
}

/// Catmull-Rom kernel (sharp, little ringing).
fn cubic(x: f32) -> f32 {
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// Filter taps for resampling `src` samples to `dst` samples: (first source index, weights).
fn taps(src: i32, dst: i32) -> Vec<(i32, Vec<f32>)> {
    let scale = dst as f32 / src as f32;
    // When shrinking, widen the kernel so every source pixel contributes (area-correct, no aliasing).
    let stretch = if scale < 1.0 { 1.0 / scale } else { 1.0 };
    let radius = 2.0 * stretch;
    (0..dst)
        .map(|i| {
            let centre = (i as f32 + 0.5) / scale - 0.5;
            let lo = (centre - radius).floor() as i32;
            let hi = (centre + radius).ceil() as i32;
            let mut w: Vec<f32> = (lo..=hi).map(|j| cubic((j as f32 - centre) / stretch)).collect();
            let sum: f32 = w.iter().sum();
            if sum.abs() > 1e-6 {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            (lo, w)
        })
        .collect()
}

fn unpack(p: u32) -> [f32; 4] {
    [(p & 0xFF) as f32, ((p >> 8) & 0xFF) as f32, ((p >> 16) & 0xFF) as f32, (p >> 24) as f32]
}

fn pack(c: [f32; 4]) -> u32 {
    let a = c[3].round().clamp(0.0, 255.0);
    // Premultiplied colour can never exceed alpha.
    let ch = |v: f32| v.round().clamp(0.0, a) as u32;
    ((a as u32) << 24) | (ch(c[2]) << 16) | (ch(c[1]) << 8) | ch(c[0])
}

/// High-quality separable resample of a premultiplied image.
pub fn resample(src: &Image, w: i32, h: i32) -> Image {
    let (w, h) = (w.max(1), h.max(1));
    if src.w <= 0 || src.h <= 0 {
        return Image::new(w, h);
    }
    if src.w == w && src.h == h {
        return src.clone();
    }
    let (sw, sh) = (src.w, src.h);
    // Horizontal pass: sw×sh → w×sh.
    let tx = taps(sw, w);
    let mut mid = vec![[0f32; 4]; (w * sh) as usize];
    for y in 0..sh {
        let row = &src.px[(y * sw) as usize..((y + 1) * sw) as usize];
        for (x, (lo, ws)) in tx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for (k, wt) in ws.iter().enumerate() {
                let p = unpack(row[(lo + k as i32).clamp(0, sw - 1) as usize]);
                for c in 0..4 {
                    acc[c] += p[c] * wt;
                }
            }
            mid[(y * w) as usize + x] = acc;
        }
    }
    // Vertical pass: w×sh → w×h.
    let ty = taps(sh, h);
    let mut out = Image::new(w, h);
    for (y, (lo, ws)) in ty.iter().enumerate() {
        for x in 0..w as usize {
            let mut acc = [0f32; 4];
            for (k, wt) in ws.iter().enumerate() {
                let p = mid[((lo + k as i32).clamp(0, sh - 1) * w) as usize + x];
                for c in 0..4 {
                    acc[c] += p[c] * wt;
                }
            }
            out.px[y * w as usize + x] = pack(acc);
        }
    }
    out
}

/// Scale `src` to fit inside a `size`×`size` square, centred, keeping its aspect ratio.
pub fn fit_square(src: &Image, size: i32) -> Image {
    let s = size as f64 / src.w.max(src.h).max(1) as f64;
    let (w, h) = (((src.w as f64) * s).round().max(1.0) as i32, ((src.h as f64) * s).round().max(1.0) as i32);
    let scaled = resample(src, w, h);
    let mut out = Image::new(size, size);
    let (ox, oy) = ((size - w) / 2, (size - h) / 2);
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x + ox, y + oy);
            if dx >= 0 && dy >= 0 && dx < size && dy < size {
                out.px[(dy * size + dx) as usize] = scaled.px[(y * w + x) as usize];
            }
        }
    }
    out
}

/// Foxy's app icon at `size`×`size` px: the peeking head, its transparent margin and the outer paws trimmed so the
/// face fills the square (the same framing as installer/foxy.ico).
pub fn icon(size: i32) -> Option<Image> {
    let src = source(pose_file(Art::Bottom, Pose::Peek))?;
    let (mut x0, mut y0, mut x1, mut y1) = (src.w, src.h, 0, 0);
    for y in 0..src.h {
        for x in 0..src.w {
            if src.px[(y * src.w + x) as usize] >> 24 > 8 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return Some(fit_square(&src, size));
    }
    let trim = (x1 - x0) * 9 / 100;
    let (x0, x1) = (x0 + trim, x1 - trim);
    let (w, h) = (x1 - x0, y1 - y0);
    let mut crop = Image::new(w, h);
    for y in 0..h {
        let s = ((y + y0) * src.w + x0) as usize;
        crop.px[(y * w) as usize..((y + 1) * w) as usize].copy_from_slice(&src.px[s..s + w as usize]);
    }
    Some(fit_square(&crop, size))
}

/// Foxy's round avatar at `size` px: the head from the bottom-edge peek pose, cropped to a circle.
pub fn avatar(size: i32) -> Option<Image> {
    pose_head(Pose::Peek, size)
}

/// [`avatar`] in another pose: the header's live state icon (thinking, typing, asking…).
pub fn pose_head(pose: Pose, size: i32) -> Option<Image> {
    let src = source(pose_file(Art::Bottom, pose))?;
    let side = src.w.min(src.h);
    let x0 = (src.w - side) / 2;
    let mut crop = Image::new(side, side);
    for y in 0..side {
        let s = (y * src.w + x0) as usize;
        crop.px[(y * side) as usize..((y + 1) * side) as usize].copy_from_slice(&src.px[s..s + side as usize]);
    }
    let mut img = resample(&crop, size, size);
    crate::gfx::circle_mask(&mut img);
    Some(img)
}

macro_rules! logos {
    ($($name:literal),* $(,)?) => {
        [$(($name, include_bytes!(concat!("../assets/providers/", $name, ".webp")) as &[u8])),*]
    };
}

/// Provider logos (96 px lossless WebP, from the MIT-licensed LobeHub icon set; the marks belong to their
/// owners). One-colour marks come in a `-dark` (white) and a `-light` (black) variant.
static LOGOS: [(&str, &[u8]); 21] = logos![
    "anthropic", "cerebras-dark", "cerebras-light", "deepseek", "fireworks", "gemini", "groq-dark", "groq-light",
    "huggingface", "lmstudio-dark", "lmstudio-light", "mistral", "ollama-dark", "ollama-light", "openai-dark",
    "openai-light", "openrouter-dark", "openrouter-light", "together", "xai-dark", "xai-light",
];

/// A provider's logo for the theme (`dark`: white marks), scaled to `size` px; None for providers without one.
pub fn provider_logo(id: &str, dark: bool, size: i32) -> Option<Arc<Image>> {
    type Logos = Mutex<HashMap<(String, bool, i32), Option<Arc<Image>>>>;
    static CACHE: OnceLock<Logos> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (id.to_string(), dark, size);
    if let Some(hit) = cache.lock().ok()?.get(&key) {
        return hit.clone();
    }
    let themed = format!("{id}-{}", if dark { "dark" } else { "light" });
    let bytes = LOGOS.iter().find(|(n, _)| *n == themed || *n == id).map(|(_, b)| *b);
    let img = bytes.and_then(decode_webp).map(|src| Arc::new(resample(&src, size, size)));
    if let Ok(mut c) = cache.lock() {
        c.insert(key, img.clone());
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pose_decodes_with_alpha_and_shares_the_scale() {
        for (i, (name, _)) in FILES.iter().enumerate() {
            let img = source(PoseFile(i)).unwrap_or_else(|| panic!("{name} did not decode"));
            assert_eq!((img.w as u32, img.h as u32), dims(PoseFile(i)));
            assert!(img.h as u32 <= SHEET_HEIGHT + 4, "{name} is taller than the sheet");
            assert!(img.px.iter().any(|p| p >> 24 == 0), "{name} has no transparent pixels");
            assert!(img.px.iter().all(|p| {
                let a = p >> 24;
                (p & 0xFF) <= a && ((p >> 8) & 0xFF) <= a && ((p >> 16) & 0xFF) <= a
            }));
        }
    }

    #[test]
    fn right_poses_touch_their_right_side() {
        let img = source(pose_file(Art::Right, Pose::Peek)).unwrap();
        let x = img.w - 1;
        assert!((0..img.h).any(|y| img.px[(y * img.w + x) as usize] >> 24 > 200));
        let img = source(pose_file(Art::Bottom, Pose::Peek)).unwrap();
        let y = img.h - 1;
        assert!((0..img.w).any(|x| img.px[(y * img.w + x) as usize] >> 24 > 200));
    }

    #[test]
    fn resample_keeps_flat_colour_and_size() {
        let src = Image { w: 10, h: 10, px: vec![0xFF20_4060; 100] };
        for (w, h) in [(4, 4), (17, 23), (10, 10)] {
            let out = resample(&src, w, h);
            assert_eq!((out.w, out.h, out.px.len()), (w, h, (w * h) as usize));
            assert!(out.px.iter().all(|&p| p == 0xFF20_4060), "{w}x{h}");
        }
    }

    #[test]
    fn orientation() {
        let img = Image { w: 2, h: 2, px: vec![1, 2, 3, 4] };
        assert_eq!(img.mirrored().px, vec![2, 1, 4, 3]);
        assert_eq!(img.rotated_180().px, vec![4, 3, 2, 1]);
    }

    #[test]
    fn every_provider_with_a_logo_decodes_in_both_themes() {
        for id in ["anthropic", "openai", "gemini", "openrouter", "groq", "mistral", "deepseek", "xai", "huggingface",
            "together", "fireworks", "cerebras", "ollama", "lmstudio"] {
            for dark in [true, false] {
                let img = provider_logo(id, dark, 24).unwrap_or_else(|| panic!("{id} dark={dark}"));
                assert_eq!((img.w, img.h), (24, 24));
                assert!(img.px.iter().any(|p| p >> 24 > 128), "{id} has visible pixels");
            }
        }
        assert!(provider_logo("custom", true, 24).is_none(), "no logo: the lettered badge is drawn");
    }
}
