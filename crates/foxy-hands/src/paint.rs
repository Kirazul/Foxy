//! Foxy Paint: a finished picture (an SVG rendered at the canvas size) turned into what a person would do in a
//! paint app with its own tools: pick an exact colour, outline a shape with the pencil, pour the bucket inside,
//! back to front, then check the canvas against the picture and repaint what is wrong.
//!
//! The picture is reduced to a few flat colours and split into regions (connected areas of one colour). A
//! region's outer outline is a closed 1 px loop, so a bucket click inside floods exactly the region. Regions are
//! painted with their holes filled, biggest first: the hole-filled regions of a partition are nested or
//! disjoint, so whatever a region covers too much is covered again by the regions inside it. Same-colour regions
//! are grouped to keep colour changes few.
//!
//! Everything is planned on a simulated canvas, starting from what the real canvas shows: the same planner draws
//! a new picture on blank paper, repaints only what changed in an edited picture, and corrects a canvas after a
//! first pass. Pure geometry, no Windows calls.

use std::collections::HashMap;

/// A colour as 0xRRGGBB.
pub type Rgb = u32;

pub fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub fn channels(c: Rgb) -> (u8, u8, u8) {
    ((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub fn hex(c: Rgb) -> String {
    format!("#{c:06x}")
}

/// Perceptual distance between two colours (weighted Euclidean, "redmean"), 0..~765.
pub fn colour_distance(a: Rgb, b: Rgb) -> f64 {
    let (r1, g1, b1) = channels(a);
    let (r2, g2, b2) = channels(b);
    let rm = (r1 as f64 + r2 as f64) / 2.0;
    let (dr, dg, db) = (r1 as f64 - r2 as f64, g1 as f64 - g2 as f64, b1 as f64 - b2 as f64);
    ((2.0 + rm / 256.0) * dr * dr + 4.0 * dg * dg + (2.0 + (255.0 - rm) / 256.0) * db * db).sqrt() / 3.0
}

/// An opaque picture, one colour per pixel, top row first.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<Rgb>,
}

impl Image {
    pub fn new(w: usize, h: usize, fill: Rgb) -> Image {
        Image { w, h, px: vec![fill; w * h] }
    }

    /// From top-down BGRA (a screen capture).
    pub fn from_bgra(bgra: &[u8], w: usize, h: usize) -> Image {
        let px = (0..w * h).map(|i| bgra.get(i * 4..i * 4 + 3).map_or(0xffffff, |p| rgb(p[2], p[1], p[0]))).collect();
        Image { w, h, px }
    }

    /// From straight RGBA, composited on white.
    pub fn from_rgba(rgba: &[u8], w: usize, h: usize) -> Image {
        let px = (0..w * h)
            .map(|i| {
                let p = &rgba[i * 4..i * 4 + 4];
                let a = p[3] as u32;
                let mix = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
                rgb(mix(p[0]), mix(p[1]), mix(p[2]))
            })
            .collect();
        Image { w, h, px }
    }

    /// As straight RGBA (for PNG files).
    pub fn to_rgba(&self) -> Vec<u8> {
        self.px.iter().flat_map(|&c| {
            let (r, g, b) = channels(c);
            [r, g, b, 255]
        }).collect()
    }

    fn at(&self, x: i64, y: i64) -> Option<Rgb> {
        (x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h).then(|| self.px[y as usize * self.w + x as usize])
    }
}

/// The picture reduced to a palette: each pixel's palette index.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub w: usize,
    pub h: usize,
    pub palette: Vec<Rgb>,
    pub labels: Vec<u16>,
}

impl Target {
    /// Reduces `img` to at most `max_colours` colours: its most common colours are kept, close ones merged
    /// (weighted by how many pixels use them), and every pixel takes the nearest. Gradients become bands.
    pub fn quantize(img: &Image, max_colours: usize) -> Target {
        let max_colours = max_colours.clamp(1, 250);
        let mut counts: HashMap<Rgb, u64> = HashMap::new();
        for &c in &img.px {
            *counts.entry(c).or_default() += 1;
        }
        // Too many distinct colours (gradients, blends): bin them to 5 bits per channel first.
        let mut colours: Vec<(Rgb, u64)> = if counts.len() > 1024 {
            let mut bins: HashMap<Rgb, (u64, u64, u64, u64)> = HashMap::new();
            for (&c, &n) in &counts {
                let (r, g, b) = channels(c);
                let e = bins.entry(c & 0xf8f8f8).or_default();
                e.0 += r as u64 * n;
                e.1 += g as u64 * n;
                e.2 += b as u64 * n;
                e.3 += n;
            }
            bins.into_values().map(|(r, g, b, n)| (rgb((r / n) as u8, (g / n) as u8, (b / n) as u8), n)).collect()
        } else {
            counts.into_iter().collect()
        };
        colours.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        colours.truncate(400);
        // Merge the closest pair (cost: distance weighted by the smaller count) until few enough are left, and
        // always merge colours that are nearly the same.
        loop {
            let n = colours.len();
            if n <= 1 {
                break;
            }
            let mut best = (usize::MAX, usize::MAX, f64::MAX);
            for i in 0..n {
                for j in i + 1..n {
                    let d = colour_distance(colours[i].0, colours[j].0);
                    let cost = d * (colours[i].1.min(colours[j].1) as f64).sqrt();
                    if cost < best.2 {
                        best = (i, j, cost);
                    }
                }
            }
            let (i, j, _) = best;
            if n <= max_colours && colour_distance(colours[i].0, colours[j].0) > 6.0 {
                break;
            }
            // The bigger colour keeps its exact value (flat fills stay exact).
            let (keep, drop) = if colours[i].1 >= colours[j].1 { (i, j) } else { (j, i) };
            colours[keep].1 += colours[drop].1;
            colours.remove(drop);
        }
        let palette: Vec<Rgb> = colours.iter().map(|c| c.0).collect();
        let mut cache: HashMap<Rgb, u16> = HashMap::new();
        let labels = img
            .px
            .iter()
            .map(|&c| {
                *cache.entry(c).or_insert_with(|| {
                    palette.iter().enumerate().min_by(|a, b| colour_distance(*a.1, c).total_cmp(&colour_distance(*b.1, c))).map_or(0, |(i, _)| i as u16)
                })
            })
            .collect();
        Target { w: img.w, h: img.h, palette, labels }
    }

    /// The picture as the planner aims at it (palette colours only).
    pub fn image(&self) -> Image {
        Image { w: self.w, h: self.h, px: self.labels.iter().map(|&l| self.palette[l as usize]).collect() }
    }
}

/// A connected area of one colour.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub colour: u16,
    /// Pixel indices (y * w + x).
    pub pixels: Vec<u32>,
    /// Bounding box of the region: x0, y0, x1, y1 (inclusive).
    pub bbox: (usize, usize, usize, usize),
    /// The region with its holes filled, over the bounding box (row-major, bbox-sized).
    filled: Vec<bool>,
    pub filled_area: usize,
}

impl Region {
    fn bw(&self) -> usize {
        self.bbox.2 - self.bbox.0 + 1
    }

    /// Whether the hole-filled region covers the image pixel (x, y).
    pub fn covers(&self, x: usize, y: usize) -> bool {
        let (x0, y0, x1, y1) = self.bbox;
        x >= x0 && x <= x1 && y >= y0 && y <= y1 && self.filled[(y - y0) * self.bw() + (x - x0)]
    }
}

/// Splits the target into regions (4-connected). Regions smaller than `min_area` pixels are merged into the
/// neighbour they share the longest border with, so specks never cost a stroke.
pub fn regions(t: &mut Target, min_area: usize) -> Vec<Region> {
    let (w, h) = (t.w, t.h);
    for _ in 0..4 {
        let (ids, comps) = components(&t.labels, w, h);
        let mut changed = false;
        for comp in comps.iter().filter(|c| c.len() < min_area) {
            let me = ids[comp[0] as usize];
            let mut border: HashMap<u16, usize> = HashMap::new();
            for &p in comp {
                let (x, y) = ((p as usize) % w, (p as usize) / w);
                for (nx, ny) in neighbours4(x, y, w, h) {
                    let q = ny * w + nx;
                    if ids[q] != me {
                        *border.entry(t.labels[q]).or_default() += 1;
                    }
                }
            }
            if let Some((&l, _)) = border.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))) {
                for &p in comp {
                    t.labels[p as usize] = l;
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let (_, comps) = components(&t.labels, w, h);
    comps
        .into_iter()
        .map(|pixels| {
            let colour = t.labels[pixels[0] as usize];
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
            for &p in &pixels {
                let (x, y) = ((p as usize) % w, (p as usize) / w);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
            let filled = fill_holes(&pixels, w, (x0, y0, x1, y1));
            let filled_area = filled.iter().filter(|&&b| b).count();
            Region { colour, pixels, bbox: (x0, y0, x1, y1), filled, filled_area }
        })
        .collect()
}

/// The 8 neighbours of a pixel inside a w x h image: Paint's bucket spreads to diagonal neighbours too, so a
/// 1-pixel line only stops it when it has no diagonal steps (see [`four_connected`]).
fn neighbours8(x: usize, y: usize, w: usize, h: usize) -> impl Iterator<Item = (usize, usize)> {
    let (x, y) = (x as i64, y as i64);
    [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)]
        .into_iter()
        .map(move |(dx, dy)| (x + dx, y + dy))
        .filter(move |&(nx, ny)| nx >= 0 && ny >= 0 && nx < w as i64 && ny < h as i64)
        .map(|(nx, ny)| (nx as usize, ny as usize))
}

/// A polyline redrawn without diagonal steps: every diagonal step of its pixel line gets the corner pixel, and
/// only the turning points are kept (Paint joins them with straight lines). A loop of it holds Paint's bucket.
pub fn four_connected(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut px: Vec<(i32, i32)> = Vec::new();
    for (i, &p) in points.iter().enumerate() {
        let line = if i == 0 { vec![p] } else { line_pixels(points[i - 1], p) };
        for q in line {
            if let Some(&last) = px.last() {
                if last == q {
                    continue;
                }
                if last.0 != q.0 && last.1 != q.1 {
                    px.push((q.0, last.1));
                }
            }
            px.push(q);
        }
    }
    // Keep the turns.
    let mut out: Vec<(i32, i32)> = Vec::with_capacity(px.len() / 4 + 2);
    for (i, &q) in px.iter().enumerate() {
        if i == 0 || i + 1 == px.len() {
            out.push(q);
            continue;
        }
        let (a, b) = (px[i - 1], px[i + 1]);
        if (q.0 - a.0, q.1 - a.1) != (b.0 - q.0, b.1 - q.1) {
            out.push(q);
        }
    }
    out
}

fn neighbours4(x: usize, y: usize, w: usize, h: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut out = [(usize::MAX, 0); 4];
    if x > 0 {
        out[0] = (x - 1, y);
    }
    if x + 1 < w {
        out[1] = (x + 1, y);
    }
    if y > 0 {
        out[2] = (x, y - 1);
    }
    if y + 1 < h {
        out[3] = (x, y + 1);
    }
    out.into_iter().filter(|p| p.0 != usize::MAX)
}

/// 4-connected components of equal labels: each pixel's component id, and each component's pixels.
fn components(labels: &[u16], w: usize, h: usize) -> (Vec<u32>, Vec<Vec<u32>>) {
    let mut ids = vec![u32::MAX; w * h];
    let mut comps = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if ids[start] != u32::MAX {
            continue;
        }
        let id = comps.len() as u32;
        let l = labels[start];
        let mut pixels = Vec::new();
        ids[start] = id;
        stack.push(start);
        while let Some(p) = stack.pop() {
            pixels.push(p as u32);
            for (nx, ny) in neighbours4(p % w, p / w, w, h) {
                let q = ny * w + nx;
                if ids[q] == u32::MAX && labels[q] == l {
                    ids[q] = id;
                    stack.push(q);
                }
            }
        }
        comps.push(pixels);
    }
    (ids, comps)
}

/// The region's pixels plus everything they enclose, over its bounding box.
fn fill_holes(pixels: &[u32], w: usize, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Vec<bool> {
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    // A padded grid: flood "outside" from the border through non-region cells.
    let (pw, ph) = (bw + 2, bh + 2);
    let mut inside = vec![false; pw * ph];
    for &p in pixels {
        let (x, y) = ((p as usize) % w - x0 + 1, (p as usize) / w - y0 + 1);
        inside[y * pw + x] = true;
    }
    let mut outside = vec![false; pw * ph];
    let mut stack = vec![0usize];
    outside[0] = true;
    while let Some(p) = stack.pop() {
        for (nx, ny) in neighbours4(p % pw, p / pw, pw, ph) {
            let q = ny * pw + nx;
            if !outside[q] && !inside[q] {
                outside[q] = true;
                stack.push(q);
            }
        }
    }
    let mut filled = vec![false; bw * bh];
    for y in 0..bh {
        for x in 0..bw {
            filled[y * bw + x] = !outside[(y + 1) * pw + x + 1];
        }
    }
    filled
}

/// One thing to do in the app. Points are canvas pixels (0..w, 0..h).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Make this the drawing colour.
    Colour(Rgb),
    /// Select the 1 px pencil.
    Pencil,
    /// Select the bucket.
    Bucket,
    /// Press at the first point, move through the others in straight lines, release. One point is a dot.
    Stroke(Vec<(i32, i32)>),
    /// A bucket click, and what it should change: about `pixels` pixels inside `bbox` (x0, y0, x1, y1).
    Fill { at: (i32, i32), pixels: usize, bbox: (i32, i32, i32, i32), region: usize },
}

/// Planner settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlanOptions {
    /// A region is left alone when at most this share of it is wrong (and at most `slack_px` pixels).
    pub slack: f64,
    pub slack_px: usize,
    /// Smallest area flooded with the bucket; smaller ones are hatched with the pencil.
    pub min_fill: usize,
    /// Douglas-Peucker tolerance for outlines, in pixels.
    pub outline_tolerance: f64,
}

impl Default for PlanOptions {
    fn default() -> Self {
        PlanOptions { slack: 0.02, slack_px: 6, min_fill: 20, outline_tolerance: 0.7 }
    }
}

/// What to play, and what the canvas will look like after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub predicted: Image,
    /// Regions painted, of all regions.
    pub painted: usize,
    pub regions: usize,
}

impl Plan {
    pub fn colours(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Colour(_))).count()
    }

    pub fn strokes(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Stroke(_))).count()
    }

    pub fn fills(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Fill { .. })).count()
    }

    /// Roughly how long playing the plan takes, in milliseconds, with the costs measured in Paint.
    pub fn estimate_ms(&self) -> u64 {
        self.steps
            .iter()
            .map(|s| match s {
                Step::Colour(_) => 450,
                Step::Pencil | Step::Bucket => 60,
                Step::Stroke(p) => 26 + p.len() as u64 / 64,
                Step::Fill { .. } => 90,
            })
            .sum()
    }
}

/// Plans painting `target` over what `canvas` shows now (same size). `no_fill` lists regions whose bucket fill
/// leaked before: they are hatched instead.
pub fn plan(target: &Target, regions: &[Region], canvas: &Image, opts: PlanOptions, no_fill: &[usize]) -> Plan {
    let (w, h) = (target.w, target.h);
    let mut sim = canvas.clone();
    debug_assert_eq!((sim.w, sim.h), (w, h));
    let n = regions.len();
    // Ancestors: the regions whose hole-filled area covers this one.
    let ancestors: Vec<Vec<usize>> = (0..n)
        .map(|i| {
            let p = regions[i].pixels[0] as usize;
            let (x, y) = (p % w, p / w);
            (0..n).filter(|&j| j != i && regions[j].filled_area > regions[i].filled_area && regions[j].covers(x, y)).collect()
        })
        .collect();
    let mut done = vec![false; n];
    let mut steps = Vec::new();
    let mut painted = 0;
    loop {
        let avail: Vec<usize> = (0..n).filter(|&i| !done[i] && ancestors[i].iter().all(|&a| done[a])).collect();
        if avail.is_empty() {
            break;
        }
        // The colour with the most area ready to paint goes next.
        let mut area: HashMap<u16, usize> = HashMap::new();
        for &i in &avail {
            *area.entry(regions[i].colour).or_default() += regions[i].filled_area;
        }
        let colour = area.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map(|(&c, _)| c).unwrap_or(0);
        let c = target.palette[colour as usize];
        let mut group: Vec<usize> = avail.into_iter().filter(|&i| regions[i].colour == colour).collect();
        group.sort_by(|&a, &b| regions[b].filled_area.cmp(&regions[a].filled_area));
        let (mut strokes, mut fills) = (Vec::new(), Vec::new());
        for i in group {
            done[i] = true;
            if paint_region(i, &regions[i], c, &mut sim, opts, no_fill.contains(&i), &mut strokes, &mut fills) {
                painted += 1;
            }
        }
        if strokes.is_empty() && fills.is_empty() {
            continue;
        }
        steps.push(Step::Colour(c));
        if !strokes.is_empty() {
            steps.push(Step::Pencil);
            steps.extend(strokes);
        }
        if !fills.is_empty() {
            steps.push(Step::Bucket);
            steps.extend(fills);
        }
    }
    Plan { steps, predicted: sim, painted, regions: n }
}

/// Plans one region on the simulated canvas; false when it is already right.
#[allow(clippy::too_many_arguments)]
fn paint_region(id: usize, r: &Region, c: Rgb, sim: &mut Image, opts: PlanOptions, no_fill: bool, strokes: &mut Vec<Step>, fills: &mut Vec<Step>) -> bool {
    let w = sim.w;
    let wrong = r.pixels.iter().filter(|&&p| sim.px[p as usize] != c).count();
    if wrong <= opts.slack_px || (wrong as f64) <= opts.slack * r.pixels.len() as f64 {
        return false;
    }
    let (x0, y0, x1, y1) = r.bbox;
    // Tiny regions: hatch their wrong pixels.
    if r.filled_area < opts.min_fill || no_fill {
        let mine: Vec<u32> = r.pixels.iter().copied().filter(|&p| sim.px[p as usize] != c).collect();
        for s in hatch(&mine, w) {
            draw(sim, &s, c);
            strokes.push(Step::Stroke(s));
        }
        return true;
    }
    // The outline of the hole-filled region, unless the canvas already shows it.
    let ring = trace(&r.filled, r.bw(), (x0, y0));
    if ring.iter().any(|&(x, y)| sim.px[y as usize * w + x as usize] != c) {
        let mut loop_pts = simplify_closed(&ring, opts.outline_tolerance);
        if loop_pts.len() > 1 {
            loop_pts.push(loop_pts[0]);
        }
        let loop_pts = four_connected(&loop_pts);
        draw(sim, &loop_pts, c);
        strokes.push(Step::Stroke(loop_pts));
    }
    // Every wrong part of the region: flooded when big enough, else hatched.
    let limit = (x0.saturating_sub(2), y0.saturating_sub(2), (x1 + 2).min(sim.w - 1), (y1 + 2).min(sim.h - 1));
    let mut seen = vec![false; (limit.2 - limit.0 + 1) * (limit.3 - limit.1 + 1)];
    let lw = limit.2 - limit.0 + 1;
    for &p in &r.pixels {
        let p = p as usize;
        let (x, y) = (p % w, p / w);
        if sim.px[p] == c || seen[(y - limit.1) * lw + (x - limit.0)] {
            continue;
        }
        let comp = flood(sim, x, y, limit);
        for &q in &comp.pixels {
            let (qx, qy) = (q as usize % w, q as usize / w);
            seen[(qy - limit.1) * lw + (qx - limit.0)] = true;
        }
        let seed = if comp.escaped || comp.pixels.len() < opts.min_fill { None } else { inner_point(&comp.pixels, w) };
        match seed {
            Some((sx, sy, depth)) if depth >= 2 => {
                for &q in &comp.pixels {
                    sim.px[q as usize] = c;
                }
                fills.push(Step::Fill { at: (sx as i32, sy as i32), pixels: comp.pixels.len(), bbox: comp.bbox, region: id });
            }
            _ => {
                // Hatch only this region's own pixels of that part (an escaped part reaches outside it).
                let mine: Vec<u32> = if comp.escaped {
                    r.pixels.iter().copied().filter(|&q| sim.px[q as usize] == sim.px[p] && comp.pixels.binary_search(&q).is_ok()).collect()
                } else {
                    comp.pixels.clone()
                };
                // A few stray pixels at the edge of a big region (the outline cut a corner by a pixel) are not worth
                // a stroke: a 1 px shift of an edge doesn't show.
                if r.pixels.len() >= 100 && (mine.len() <= 3 || (comp.escaped && mine.len() * 100 <= r.pixels.len().max(300))) {
                    continue;
                }
                for s in hatch(&mine, w) {
                    draw(sim, &s, c);
                    strokes.push(Step::Stroke(s));
                }
            }
        }
    }
    true
}

struct Flood {
    /// Sorted pixel indices.
    pixels: Vec<u32>,
    bbox: (i32, i32, i32, i32),
    /// It reached the limit box: the area is not closed around the region.
    escaped: bool,
}

/// The 4-connected area of one colour around (x, y), as Paint's bucket floods it, stopping at `limit`.
fn flood(img: &Image, x: usize, y: usize, limit: (usize, usize, usize, usize)) -> Flood {
    let w = img.w;
    let colour = img.px[y * w + x];
    let lw = limit.2 - limit.0 + 1;
    let mut seen = vec![false; lw * (limit.3 - limit.1 + 1)];
    let mut stack = vec![(x, y)];
    seen[(y - limit.1) * lw + (x - limit.0)] = true;
    let mut pixels = Vec::new();
    let mut escaped = false;
    let mut bbox = (x as i32, y as i32, x as i32, y as i32);
    while let Some((px, py)) = stack.pop() {
        pixels.push((py * w + px) as u32);
        bbox = (bbox.0.min(px as i32), bbox.1.min(py as i32), bbox.2.max(px as i32), bbox.3.max(py as i32));
        if px == limit.0 || py == limit.1 || px == limit.2 || py == limit.3 {
            escaped = true;
        }
        for (nx, ny) in neighbours8(px, py, img.w, img.h) {
            if nx < limit.0 || ny < limit.1 || nx > limit.2 || ny > limit.3 {
                continue;
            }
            let k = (ny - limit.1) * lw + (nx - limit.0);
            if !seen[k] && img.px[ny * w + nx] == colour {
                seen[k] = true;
                stack.push((nx, ny));
            }
        }
    }
    pixels.sort_unstable();
    Flood { pixels, bbox, escaped }
}

/// The pixel of an area farthest from its edge (4-connected distance), and that distance (1 = on the edge).
fn inner_point(pixels: &[u32], w: usize) -> Option<(usize, usize, u32)> {
    let set: std::collections::HashSet<u32> = pixels.iter().copied().collect();
    let mut dist: HashMap<u32, u32> = HashMap::new();
    let mut queue = std::collections::VecDeque::new();
    for &p in pixels {
        let (x, y) = (p as usize % w, p as usize / w);
        let edge = x == 0 || y == 0 || [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)].iter().any(|&(nx, ny)| nx >= w || !set.contains(&((ny * w + nx) as u32)));
        if edge {
            dist.insert(p, 1);
            queue.push_back(p);
        }
    }
    while let Some(p) = queue.pop_front() {
        let d = dist[&p];
        let (x, y) = (p as usize % w, p as usize / w);
        for (nx, ny) in [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)] {
            if nx >= w {
                continue;
            }
            let q = (ny * w + nx) as u32;
            if set.contains(&q) && !dist.contains_key(&q) {
                dist.insert(q, d + 1);
                queue.push_back(q);
            }
        }
    }
    let best = dist.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))?;
    Some((*best.0 as usize % w, *best.0 as usize / w, *best.1))
}

/// Pencil strokes covering exactly `pixels`: one run per row, chained into a zig-zag while the step from one
/// row's run to the next stays inside the set (so the pen lifts rarely).
fn hatch(pixels: &[u32], w: usize) -> Vec<Vec<(i32, i32)>> {
    let set: std::collections::HashSet<u32> = pixels.iter().copied().collect();
    let mut ps: Vec<u32> = pixels.to_vec();
    ps.sort_unstable();
    ps.dedup();
    // Runs per row: (y, x0, x1).
    let mut runs: Vec<(i32, i32, i32)> = Vec::new();
    let mut i = 0;
    while i < ps.len() {
        let start = ps[i] as usize;
        let mut end = start;
        while i + 1 < ps.len() && ps[i + 1] as usize == end + 1 && !(end + 1).is_multiple_of(w) {
            end += 1;
            i += 1;
        }
        runs.push(((start / w) as i32, (start % w) as i32, (end % w) as i32));
        i += 1;
    }
    let inside = |a: (i32, i32), b: (i32, i32)| {
        four_connected(&[a, b]).windows(2).all(|s| line_pixels(s[0], s[1]).iter().all(|&(x, y)| x >= 0 && y >= 0 && set.contains(&((y as usize * w + x as usize) as u32))))
    };
    let mut used = vec![false; runs.len()];
    let mut out = Vec::new();
    for first in 0..runs.len() {
        if used[first] {
            continue;
        }
        used[first] = true;
        let (y, x0, x1) = runs[first];
        let mut stroke = if x1 > x0 { vec![(x0, y), (x1, y)] } else { vec![(x0, y)] };
        loop {
            let at = *stroke.last().expect("not empty");
            // The next row's runs, nearest end first.
            let mut best: Option<(usize, i32, bool)> = None;
            for (k, r) in runs.iter().enumerate() {
                if used[k] || r.0 != at.1 + 1 {
                    continue;
                }
                for (end, rev) in [(r.1, false), (r.2, true)] {
                    let d = (end - at.0).abs();
                    if best.is_none_or(|b| d < b.1) && inside(at, (end, r.0)) {
                        best = Some((k, d, rev));
                    }
                }
            }
            let Some((k, _, rev)) = best else { break };
            used[k] = true;
            let (ry, rx0, rx1) = runs[k];
            let (a, b) = if rev { (rx1, rx0) } else { (rx0, rx1) };
            stroke.push((a, ry));
            if b != a {
                stroke.push((b, ry));
            }
        }
        out.push(stroke);
    }
    out
}

/// The pixels of a Bresenham segment.
fn line_pixels(a: (i32, i32), b: (i32, i32)) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    let ((mut x, mut y), (x1, y1)) = (a, b);
    let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
    let (sx, sy) = (if x < x1 { 1 } else { -1 }, if y < y1 { 1 } else { -1 });
    let mut err = dx + dy;
    loop {
        out.push((x, y));
        if x == x1 && y == y1 {
            return out;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// The outer boundary of a mask (Moore neighbour tracing, clockwise), as image pixels. `origin` is the image
/// position of the mask's (0, 0).
fn trace(mask: &[bool], mw: usize, origin: (usize, usize)) -> Vec<(i32, i32)> {
    let mh = mask.len() / mw.max(1);
    let set = |x: i64, y: i64| x >= 0 && y >= 0 && (x as usize) < mw && (y as usize) < mh && mask[y as usize * mw + x as usize];
    let Some(first) = mask.iter().position(|&b| b) else { return Vec::new() };
    let s = ((first % mw) as i64, (first / mw) as i64);
    const DIRS: [(i64, i64); 8] = [(-1, 0), (-1, -1), (0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1)];
    let dir_of = |d: (i64, i64)| DIRS.iter().position(|&k| k == d).unwrap_or(0);
    let mut out = vec![s];
    let (mut c, mut b) = (s, (s.0 - 1, s.1));
    let mut second: Option<(i64, i64)> = None;
    for _ in 0..(mask.len() * 4 + 16) {
        let k = dir_of((b.0 - c.0, b.1 - c.1));
        let mut next = None;
        for i in 1..=8 {
            let kk = (k + i) % 8;
            let n = (c.0 + DIRS[kk].0, c.1 + DIRS[kk].1);
            if set(n.0, n.1) {
                let prev = DIRS[(kk + 7) % 8];
                next = Some((n, (c.0 + prev.0, c.1 + prev.1)));
                break;
            }
        }
        let Some((n, nb)) = next else { break };
        if c == s {
            match second {
                None => second = Some(n),
                Some(p) if p == n => break,
                Some(_) => {}
            }
        }
        b = nb;
        c = n;
        out.push(c);
    }
    // The loop ends where it started; keep the start once.
    if out.len() > 1 && out.last() == out.first() {
        out.pop();
    }
    out.into_iter().map(|(x, y)| (x as i32 + origin.0 as i32, y as i32 + origin.1 as i32)).collect()
}

fn seg_dist(p: (i32, i32), a: (i32, i32), b: (i32, i32)) -> f64 {
    let (px, py, ax, ay, bx, by) = (p.0 as f64, p.1 as f64, a.0 as f64, a.1 as f64, b.0 as f64, b.1 as f64);
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (px - ax - t * dx).hypot(py - ay - t * dy)
}

/// Douglas-Peucker on an open polyline (keeps both ends).
fn simplify(pts: &[(i32, i32)], tol: f64) -> Vec<(i32, i32)> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0, pts.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        let (mut best, mut at) = (0.0, 0);
        for i in a + 1..b {
            let d = seg_dist(pts[i], pts[a], pts[b]);
            if d > best {
                best = d;
                at = i;
            }
        }
        if best > tol {
            keep[at] = true;
            stack.push((a, at));
            stack.push((at, b));
        }
    }
    pts.iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| *p).collect()
}

/// Douglas-Peucker on a closed loop (split at its start and the point farthest from it); no repeated end.
fn simplify_closed(ring: &[(i32, i32)], tol: f64) -> Vec<(i32, i32)> {
    if ring.len() < 4 {
        return ring.to_vec();
    }
    let far = (0..ring.len()).max_by_key(|&i| {
        let (dx, dy) = ((ring[i].0 - ring[0].0) as i64, (ring[i].1 - ring[0].1) as i64);
        dx * dx + dy * dy
    }).unwrap_or(0);
    if far == 0 {
        return vec![ring[0]];
    }
    let mut a = simplify(&ring[..=far], tol);
    let mut tail: Vec<(i32, i32)> = ring[far..].to_vec();
    tail.push(ring[0]);
    let b = simplify(&tail, tol);
    a.extend_from_slice(&b[1..b.len() - 1]);
    a
}

/// Draws a 1 px polyline (Bresenham, as Paint's pencil does) on the image.
pub fn draw(img: &mut Image, pts: &[(i32, i32)], c: Rgb) {
    let mut put = |x: i32, y: i32| {
        if x >= 0 && y >= 0 && (x as usize) < img.w && (y as usize) < img.h {
            img.px[y as usize * img.w + x as usize] = c;
        }
    };
    if pts.len() == 1 {
        put(pts[0].0, pts[0].1);
    }
    for s in pts.windows(2) {
        let ((mut x, mut y), (x1, y1)) = (s[0], s[1]);
        let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
        let (sx, sy) = (if x < x1 { 1 } else { -1 }, if y < y1 { 1 } else { -1 });
        let mut err = dx + dy;
        loop {
            put(x, y);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }
}

/// Simulates a bucket click on the image (exact colour, 4-connected); the number of pixels changed.
pub fn bucket(img: &mut Image, x: usize, y: usize, c: Rgb) -> usize {
    if x >= img.w || y >= img.h || img.px[y * img.w + x] == c {
        return 0;
    }
    let f = flood(img, x, y, (0, 0, img.w - 1, img.h - 1));
    for &p in &f.pixels {
        img.px[p as usize] = c;
    }
    f.pixels.len()
}

/// How close a canvas is to the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Similarity {
    /// Share of pixels whose colour is right (within a colour tolerance), forgiving a 1 px offset at edges.
    pub accuracy: f64,
    /// Mean intersection over union of each palette colour's area (colours over 0.2% of the picture).
    pub colour_iou: f64,
}

impl Similarity {
    pub fn describe(&self) -> String {
        format!("similarity {:.2} (pixel colours {:.0}% right, colour areas IoU {:.2})", self.score(), self.accuracy * 100.0, self.colour_iou)
    }

    /// One number: the mean of both.
    pub fn score(&self) -> f64 {
        (self.accuracy + self.colour_iou) / 2.0
    }
}

/// Colour tolerance for "the right colour" (redmean distance).
const COLOUR_TOL: f64 = 28.0;

/// Compares a canvas with the target (same size).
pub fn similarity(target: &Target, canvas: &Image) -> Similarity {
    let (w, h) = (target.w, target.h);
    let want = target.image();
    let near = |a: Rgb, b: Rgb| a == b || colour_distance(a, b) <= COLOUR_TOL;
    let mut right = 0usize;
    for y in 0..h {
        for x in 0..w {
            let (t, c) = (want.px[y * w + x], canvas.px[y * w + x]);
            let ok = near(t, c) || {
                let mut any = false;
                'n: for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        if let Some(n) = want.at(x as i64 + dx, y as i64 + dy)
                            && near(n, c)
                        {
                            any = true;
                            break 'n;
                        }
                    }
                }
                any
            };
            right += ok as usize;
        }
    }
    // Each canvas pixel's palette colour, when it is near one.
    let k = target.palette.len();
    let mut inter = vec![0usize; k];
    let mut tsum = vec![0usize; k];
    let mut csum = vec![0usize; k];
    let mut cache: HashMap<Rgb, Option<usize>> = HashMap::new();
    for i in 0..w * h {
        let tl = target.labels[i] as usize;
        tsum[tl] += 1;
        let c = canvas.px[i];
        let cl = *cache.entry(c).or_insert_with(|| {
            target.palette.iter().enumerate().map(|(j, &p)| (j, colour_distance(p, c))).min_by(|a, b| a.1.total_cmp(&b.1)).filter(|(_, d)| *d <= COLOUR_TOL).map(|(j, _)| j)
        });
        if let Some(cl) = cl {
            csum[cl] += 1;
            if cl == tl {
                inter[tl] += 1;
            }
        }
    }
    let min_area = (w * h) / 500;
    let ious: Vec<f64> = (0..k)
        .filter(|&j| tsum[j] > min_area.max(1))
        .map(|j| inter[j] as f64 / (tsum[j] + csum[j] - inter[j]).max(1) as f64)
        .collect();
    Similarity {
        accuracy: right as f64 / (w * h).max(1) as f64,
        colour_iou: if ious.is_empty() { 1.0 } else { ious.iter().sum::<f64>() / ious.len() as f64 },
    }
}

/// The regions that still differ on the canvas: the share of each region's pixels with the wrong colour.
pub fn wrong_regions(target: &Target, regions: &[Region], canvas: &Image, min_share: f64) -> Vec<usize> {
    regions
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            let c = target.palette[r.colour as usize];
            let bad = r.pixels.iter().filter(|&&p| colour_distance(canvas.px[p as usize], c) > COLOUR_TOL).count();
            bad > 8 && bad as f64 > min_share * r.pixels.len() as f64
        })
        .map(|(i, _)| i)
        .collect()
}

/// Snaps canvas colours that are near a palette colour onto it (screen captures may be off by a unit or two),
/// so the planner sees exact colours.
pub fn snap(canvas: &mut Image, palette: &[Rgb]) {
    let mut cache: HashMap<Rgb, Rgb> = HashMap::new();
    for c in canvas.px.iter_mut() {
        *c = *cache.entry(*c).or_insert_with(|| {
            palette.iter().copied().find(|&p| colour_distance(p, *c) <= 4.0).unwrap_or(*c)
        });
    }
}

/// The image as a PNG file.
pub fn png(img: &Image) -> anyhow::Result<Vec<u8>> {
    let mut pm = resvg::tiny_skia::Pixmap::new(img.w as u32, img.h as u32).ok_or_else(|| anyhow::anyhow!("empty image"))?;
    for (d, &c) in pm.data_mut().chunks_mut(4).zip(&img.px) {
        let (r, g, b) = channels(c);
        d.copy_from_slice(&[r, g, b, 255]);
    }
    pm.encode_png().map_err(|e| anyhow::anyhow!("PNG encoding failed: {e}"))
}

/// Renders an SVG as the target of a canvas of `w` x `h` pixels: crisp edges, fitted and centred on white.
pub fn render_target(svg: &str, w: usize, h: usize) -> anyhow::Result<Image> {
    let pic = crate::picture::render_svg_with(svg, w as u32, h as u32, true)?;
    let small = Image::from_rgba(&pic.rgba, pic.w as usize, pic.h as usize);
    let mut out = Image::new(w, h, 0xffffff);
    let (ox, oy) = ((w.saturating_sub(small.w)) / 2, (h.saturating_sub(small.h)) / 2);
    for y in 0..small.h.min(h) {
        for x in 0..small.w.min(w) {
            out.px[(y + oy) * w + x + ox] = small.px[y * small.w + x];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 40 x 30 picture: sky blue, a green ground band, a red square with a yellow window inside, a black dot.
    fn scene() -> Image {
        let (w, h) = (40, 30);
        let mut img = Image::new(w, h, rgb(120, 190, 255));
        for y in 0..h {
            for x in 0..w {
                let c = if y >= 22 {
                    rgb(60, 170, 60)
                } else if (8..20).contains(&x) && (8..22).contains(&y) {
                    if (11..15).contains(&x) && (11..15).contains(&y) { rgb(255, 220, 0) } else { rgb(200, 30, 30) }
                } else {
                    rgb(120, 190, 255)
                };
                img.px[y * w + x] = c;
            }
        }
        img.px[3 * w + 30] = 0;
        img
    }

    fn exact() -> PlanOptions {
        PlanOptions { slack_px: 0, ..PlanOptions::default() }
    }

    fn play(plan: &Plan, canvas: &Image) -> Image {
        let mut img = canvas.clone();
        let mut colour = 0;
        for s in &plan.steps {
            match s {
                Step::Colour(c) => colour = *c,
                Step::Stroke(p) => draw(&mut img, p, colour),
                Step::Fill { at, .. } => {
                    bucket(&mut img, at.0 as usize, at.1 as usize, colour);
                }
                _ => {}
            }
        }
        img
    }

    #[test]
    fn quantizing_keeps_flat_colours_exact_and_merges_close_ones() {
        let mut img = scene();
        // A near-duplicate of the sky colour on a few pixels merges into it.
        img.px[0] = rgb(121, 190, 254);
        let t = Target::quantize(&img, 8);
        assert_eq!(t.palette.len(), 5, "{:?}", t.palette.iter().map(|&c| hex(c)).collect::<Vec<_>>());
        assert!(t.palette.contains(&rgb(200, 30, 30)) && t.palette.contains(&0));
        assert_eq!(t.palette[t.labels[0] as usize], rgb(120, 190, 255));
        // Asked for fewer colours, the smallest areas merge first.
        assert_eq!(Target::quantize(&img, 3).palette.len(), 3);
    }

    #[test]
    fn regions_fill_their_holes_and_specks_merge() {
        let mut t = Target::quantize(&scene(), 8);
        let rs = regions(&mut t, 1);
        assert_eq!(rs.len(), 5);
        let red = rs.iter().find(|r| t.palette[r.colour as usize] == rgb(200, 30, 30)).unwrap();
        assert_eq!(red.pixels.len(), 12 * 14 - 16);
        assert_eq!(red.filled_area, 12 * 14, "the window hole counts as filled");
        assert!(red.covers(12, 12) && !red.covers(5, 5));
        // With a 2 px minimum, the single black pixel joins the sky.
        let mut t2 = Target::quantize(&scene(), 8);
        assert_eq!(regions(&mut t2, 2).len(), 4);
    }

    #[test]
    fn tracing_follows_the_outer_boundary_clockwise() {
        // A 3 x 2 block: the ring visits its 6 pixels once.
        let mask = vec![true; 6];
        let ring = trace(&mask, 3, (10, 20));
        assert_eq!(ring, vec![(10, 20), (11, 20), (12, 20), (12, 21), (11, 21), (10, 21)]);
        // An L shape with a one-pixel spur: the spur is walked out and back.
        let l = [true, false, false, true, true, true];
        let ring = trace(&l, 3, (0, 0));
        assert_eq!(ring.first(), Some(&(0, 0)));
        assert!(ring.contains(&(2, 1)));
        assert_eq!(trace(&[true], 1, (5, 5)), vec![(5, 5)]);
    }

    #[test]
    fn closed_simplification_keeps_corners() {
        let mut ring = Vec::new();
        for x in 0..10 {
            ring.push((x, 0));
        }
        for y in 1..10 {
            ring.push((9, y));
        }
        for x in (0..9).rev() {
            ring.push((x, 9));
        }
        for y in (1..9).rev() {
            ring.push((0, y));
        }
        let s = simplify_closed(&ring, 0.7);
        assert_eq!(s.len(), 4, "{s:?}");
        for corner in [(0, 0), (9, 0), (9, 9), (0, 9)] {
            assert!(s.contains(&corner));
        }
    }

    #[test]
    fn a_plan_paints_the_picture_exactly_on_blank_paper() {
        let img = scene();
        let mut t = Target::quantize(&img, 8);
        let rs = regions(&mut t, 1);
        let blank = Image::new(img.w, img.h, 0xffffff);
        let p = plan(&t, &rs, &blank, exact(), &[]);
        let out = play(&p, &blank);
        assert_eq!(out, p.predicted, "the plan's own prediction is what playing it gives");
        let s = similarity(&t, &out);
        assert!(s.accuracy > 0.99 && s.colour_iou > 0.97, "{s:?}");
        // Five colours: each picked once, the sky before the house, the window after the house.
        assert_eq!(p.colours(), 5, "{:?}", p.steps);
        let order: Vec<Rgb> = p.steps.iter().filter_map(|s| if let Step::Colour(c) = s { Some(*c) } else { None }).collect();
        let pos = |c: Rgb| order.iter().position(|&o| o == c).unwrap();
        assert!(pos(rgb(200, 30, 30)) < pos(rgb(255, 220, 0)));
        assert!(p.fills() >= 3);
    }

    #[test]
    fn an_edit_repaints_only_what_changed() {
        let img = scene();
        let mut t = Target::quantize(&img, 8);
        let rs = regions(&mut t, 1);
        let blank = Image::new(img.w, img.h, 0xffffff);
        let first = plan(&t, &rs, &blank, exact(), &[]);
        // Same picture again over the finished canvas: nothing to do.
        let again = plan(&t, &rs, &first.predicted, exact(), &[]);
        assert!(again.steps.is_empty(), "{:?}", again.steps);
        // The window turns blue: only that colour is picked.
        let mut edited = img.clone();
        for y in 11..15 {
            for x in 11..15 {
                edited.px[y * img.w + x] = rgb(0, 0, 255);
            }
        }
        let mut t2 = Target::quantize(&edited, 8);
        let rs2 = regions(&mut t2, 1);
        let p = plan(&t2, &rs2, &first.predicted, exact(), &[]);
        assert_eq!(p.colours(), 1, "{:?}", p.steps);
        assert_eq!(play(&p, &first.predicted), t2.image());
    }

    #[test]
    fn leaky_regions_are_hatched_instead() {
        let img = scene();
        let mut t = Target::quantize(&img, 8);
        let rs = regions(&mut t, 1);
        let blank = Image::new(img.w, img.h, 0xffffff);
        let red = rs.iter().position(|r| t.palette[r.colour as usize] == rgb(200, 30, 30)).unwrap();
        let p = plan(&t, &rs, &blank, exact(), &[red]);
        assert!(!p.steps.iter().any(|s| matches!(s, Step::Fill { region, .. } if *region == red)));
        let s = similarity(&t, &play(&p, &blank));
        assert!(s.accuracy > 0.99, "{s:?}");
    }

    #[test]
    fn similarity_notices_wrong_colours() {
        let img = scene();
        let mut t = Target::quantize(&img, 8);
        let rs = regions(&mut t, 1);
        let blank = Image::new(img.w, img.h, 0xffffff);
        let s = similarity(&t, &blank);
        assert!(s.accuracy < 0.2 && s.colour_iou < 0.1, "{s:?}");
        assert_eq!(wrong_regions(&t, &rs, &blank, 0.1).len(), 4, "every region but the 1 px dot");
        let mut c = t.image();
        c.px[0] = rgb(121, 191, 254);
        snap(&mut c, &t.palette);
        assert_eq!(c, t.image());
    }

    #[test]
    fn bresenham_matches_the_pencil() {
        let mut img = Image::new(5, 5, 0xffffff);
        draw(&mut img, &[(0, 0), (4, 2)], 0);
        let black: Vec<usize> = (0..25).filter(|&i| img.px[i] == 0).collect();
        assert_eq!(black.len(), 5);
        // Paint's bucket crosses its diagonal steps; the same line without them splits the square.
        assert_eq!(bucket(&mut img.clone(), 4, 4, 0xff0000), 20);
        let mut img = Image::new(5, 5, 0xffffff);
        draw(&mut img, &four_connected(&[(0, 0), (4, 2)]), 0);
        let n = bucket(&mut img, 4, 4, 0xff0000);
        assert!(n > 5 && n < 18, "the line splits the square: {n}");
        assert_eq!(bucket(&mut img, 4, 4, 0xff0000), 0, "same colour: nothing");
    }

    #[test]
    fn outlines_have_no_diagonal_steps_so_the_bucket_stays_inside() {
        let pts = four_connected(&[(0, 0), (10, 3), (12, 12), (0, 0)]);
        assert_eq!(pts.first(), Some(&(0, 0)));
        assert_eq!(pts.last(), Some(&(0, 0)));
        for s in pts.windows(2) {
            assert!(s[0].0 == s[1].0 || s[0].1 == s[1].1, "a diagonal segment {s:?}");
        }
        // A diagonal 1-pixel loop leaks out of an 8-connected bucket; its 4-connected version doesn't.
        let ring = [(10, 2), (18, 10), (10, 18), (2, 10), (10, 2)];
        let mut leaky = Image::new(21, 21, 0xffffff);
        draw(&mut leaky, &ring, 0);
        assert_eq!(bucket(&mut leaky, 10, 10, 0xff0000), 21 * 21 - 32);
        let mut tight = Image::new(21, 21, 0xffffff);
        draw(&mut tight, &four_connected(&ring), 0);
        let inside = bucket(&mut tight, 10, 10, 0xff0000);
        assert!(inside < 200, "{inside}");
        assert_eq!(tight.px[0], 0xffffff);
    }
}
