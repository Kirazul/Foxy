//! Foxy Ink: a drawing described as vectors, turned into precise mouse strokes on a canvas.
//!
//! The model writes a small text program (one command per line or separated by `;`) in a design space of
//! 1000 x 1000 units by default. Foxy fits that space into the canvas on screen (same scale on both axes,
//! centred), flattens curves to within a tolerance in screen pixels, orders the strokes to keep pen-up travel
//! short, splits very long strokes, and the hands play them back as real button-down / moves / button-up
//! (see [`crate::stroke`]). After drawing, [`rasterize`] and [`score`] compare what the canvas shows with what
//! was meant.
//!
//! ```text
//! view 1000 700                       design space (default 1000 1000)
//! pen pencil black 3                  tool, colour (name or #rrggbb) and size, any order; key=value works too
//! M 100 600 L 500 250 L 900 600 Z     SVG path data: M L H V C S Q T A Z, lower case = relative
//! path M10 10 h 50 v 50               the same, with an explicit keyword
//! line x1 y1 x2 y2                    polyline x y x y ...      polygon x y x y ... (closed)
//! rect x y w h [r]                    circle cx cy r            ellipse cx cy rx ry
//! arc cx cy r start end               angles in degrees, 0 = right, clockwise on screen (y grows down)
//! dot x y                             fill x y                  (bucket fill at a point, with the pen colour)
//! ```
//!
//! Everything here is plain geometry: no Windows calls, fully unit tested.

use std::f64::consts::PI;

use anyhow::{Result, anyhow, bail};

/// A point in design units or in screen pixels.
pub type Pt = (f64, f64);

/// The default design space: 0..1000 on both axes.
pub const DEFAULT_VIEW: (f64, f64) = (1000.0, 1000.0);
/// Most commands accepted in one drawing, so a runaway program can't keep the mouse forever.
const MAX_COMMANDS: usize = 2000;
/// Most screen points in one drawing after flattening.
const MAX_POINTS: usize = 60_000;

/// A pen: what the app should select before the strokes that follow. Everything optional: unset keeps the app's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pen {
    /// "pencil", "brush", "marker", "eraser", "fill", "airbrush", "crayon"…
    pub tool: Option<String>,
    /// A colour name ("red", "rouge") or "#rrggbb".
    pub color: Option<String>,
    /// Stroke width in screen pixels (the app picks its closest size).
    pub size: Option<f64>,
}

impl Pen {
    pub fn is_empty(&self) -> bool {
        self.tool.is_none() && self.color.is_none() && self.size.is_none()
    }

    /// "pencil, red, 3 px".
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = &self.tool {
            parts.push(t.clone());
        }
        if let Some(c) = &self.color {
            parts.push(c.clone());
        }
        if let Some(s) = self.size {
            parts.push(format!("{s:.0} px"));
        }
        if parts.is_empty() { "the current pen".into() } else { parts.join(", ") }
    }

    /// The pen colour as RGB, when it is "#rrggbb", "#rgb" or a common colour name (English or French).
    pub fn rgb(&self) -> Option<(u8, u8, u8)> {
        parse_color(self.color.as_deref()?)
    }
}

/// Common colour names (English and French) and their RGB.
pub const COLORS: &[(&str, (u8, u8, u8))] = &[
    ("black", (0, 0, 0)),
    ("noir", (0, 0, 0)),
    ("white", (255, 255, 255)),
    ("blanc", (255, 255, 255)),
    ("gray", (127, 127, 127)),
    ("grey", (127, 127, 127)),
    ("gris", (127, 127, 127)),
    ("red", (237, 28, 36)),
    ("rouge", (237, 28, 36)),
    ("dark red", (136, 0, 21)),
    ("rouge foncé", (136, 0, 21)),
    ("orange", (255, 127, 39)),
    ("yellow", (255, 242, 0)),
    ("jaune", (255, 242, 0)),
    ("green", (34, 177, 76)),
    ("vert", (34, 177, 76)),
    ("blue", (63, 72, 204)),
    ("bleu", (63, 72, 204)),
    ("indigo", (63, 72, 204)),
    ("turquoise", (0, 162, 232)),
    ("cyan", (0, 162, 232)),
    ("purple", (163, 73, 164)),
    ("violet", (163, 73, 164)),
    ("brown", (185, 122, 87)),
    ("marron", (185, 122, 87)),
    ("pink", (255, 174, 201)),
    ("rose", (255, 174, 201)),
    ("gold", (255, 201, 14)),
    ("or", (255, 201, 14)),
    ("light blue", (153, 217, 234)),
    ("bleu clair", (153, 217, 234)),
    ("lime", (181, 230, 29)),
    ("citron vert", (181, 230, 29)),
    ("sky blue", (153, 217, 234)),
    // Paint's own palette names (English and French).
    ("bleu indigo", (63, 72, 204)),
    ("gray-50%", (127, 127, 127)),
    ("gris 50 %", (127, 127, 127)),
    ("gris 50%", (127, 127, 127)),
    ("gray-25%", (195, 195, 195)),
    ("gris 25 %", (195, 195, 195)),
    ("gris 25%", (195, 195, 195)),
    ("light gray", (195, 195, 195)),
    ("gris clair", (195, 195, 195)),
    ("light yellow", (239, 228, 176)),
    ("jaune clair", (239, 228, 176)),
    ("light turquoise", (153, 217, 234)),
    ("turquoise clair", (153, 217, 234)),
    ("blue-gray", (112, 146, 190)),
    ("bleu-gris", (112, 146, 190)),
    ("lavender", (200, 191, 231)),
    ("lavande", (200, 191, 231)),
];

/// "#ff8800", "#f80", "ff8800" or a name from [`COLORS`].
pub fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let t = s.trim().to_lowercase();
    if let Some(&(_, rgb)) = COLORS.iter().find(|(n, _)| *n == t) {
        return Some(rgb);
    }
    let hex = t.strip_prefix('#').unwrap_or(&t);
    let byte = |i: usize, n: usize| u8::from_str_radix(hex.get(i..i + n)?, 16).ok();
    match hex.len() {
        6 => Some((byte(0, 2)?, byte(2, 2)?, byte(4, 2)?)),
        3 => Some((byte(0, 1)? * 17, byte(1, 1)? * 17, byte(2, 1)? * 17)),
        _ => None,
    }
}

/// One piece of a sub-path, after its start point.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Seg {
    Line(Pt),
    Quad(Pt, Pt),
    Cubic(Pt, Pt, Pt),
    /// An elliptical arc in centre form: centre, radii, x-axis rotation (rad), start angle and sweep (rad).
    Arc { c: Pt, rx: f64, ry: f64, phi: f64, t0: f64, dt: f64 },
}

/// A connected run of segments, open or closed.
#[derive(Clone, Debug, PartialEq)]
struct SubPath {
    start: Pt,
    segs: Vec<Seg>,
    closed: bool,
}

impl SubPath {
    /// Where the pen is at the end of this run.
    fn end(&self) -> Pt {
        if self.closed {
            return self.start;
        }
        match self.segs.last() {
            None => self.start,
            Some(Seg::Line(p) | Seg::Quad(_, p) | Seg::Cubic(_, _, p)) => *p,
            Some(&Seg::Arc { c, rx, ry, phi, t0, dt }) => {
                let t = t0 + dt;
                let (x, y) = (rx * t.cos(), ry * t.sin());
                (c.0 + x * phi.cos() - y * phi.sin(), c.1 + x * phi.sin() + y * phi.cos())
            }
        }
    }
}

/// What a drawing does, in order.
#[derive(Clone, Debug, PartialEq)]
enum Item {
    Pen(Pen),
    Shape(SubPath),
    Fill(Pt),
}

/// A parsed drawing in design units.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawing {
    /// The design space (width, height).
    pub view: (f64, f64),
    items: Vec<Item>,
}

/// One step of the plan in screen pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Select this pen in the app before the next strokes.
    Pen(Pen),
    /// Press at the first point, move through the others, release. One point = a dot.
    Stroke(Vec<Pt>),
    /// Bucket fill at a point (with the current pen colour).
    Fill(Pt),
}

/// How the design space maps to the canvas: screen = design · scale + offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub scale: f64,
    pub dx: f64,
    pub dy: f64,
}

impl Fit {
    /// Fits a design space of `view` into the canvas `(x, y, w, h)` with the same scale on both axes, centred,
    /// leaving `margin` pixels on every side so strokes never touch the canvas edge (or its resize handles).
    pub fn new(view: (f64, f64), canvas: (f64, f64, f64, f64), margin: f64) -> Fit {
        let (x, y, w, h) = canvas;
        let m = margin.clamp(0.0, (w.min(h) / 2.0 - 1.0).max(0.0));
        let (aw, ah) = ((w - 2.0 * m).max(1.0), (h - 2.0 * m).max(1.0));
        let scale = (aw / view.0.max(1e-9)).min(ah / view.1.max(1e-9));
        Fit { scale, dx: x + m + (aw - view.0 * scale) / 2.0, dy: y + m + (ah - view.1 * scale) / 2.0 }
    }

    pub fn apply(&self, p: Pt) -> Pt {
        (p.0 * self.scale + self.dx, p.1 * self.scale + self.dy)
    }

    /// The design point under a screen point.
    pub fn invert(&self, p: Pt) -> Pt {
        ((p.0 - self.dx) / self.scale, (p.1 - self.dy) / self.scale)
    }
}

impl Drawing {
    /// Parses the ink program (see the module docs). Errors name the line that is wrong.
    pub fn parse(src: &str) -> Result<Drawing> {
        let mut d = Drawing { view: DEFAULT_VIEW, items: Vec::new() };
        let lines: Vec<&str> = src.split(['\n', ';']).map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with('#')).collect();
        if lines.len() > MAX_COMMANDS {
            bail!("the drawing has {} commands; at most {MAX_COMMANDS}", lines.len());
        }
        for line in lines {
            d.parse_line(line).map_err(|e| anyhow!("in \"{}\": {e}", foxy_core::clip(line, 60)))?;
        }
        if !d.items.iter().any(|i| matches!(i, Item::Shape(_) | Item::Fill(_))) {
            bail!("the drawing has nothing to draw");
        }
        Ok(d)
    }

    fn parse_line(&mut self, line: &str) -> Result<()> {
        let first = line.chars().next().unwrap_or(' ');
        if "MmLlHhVvCcSsQqTtAaZz".contains(first) && !line.split_whitespace().next().is_some_and(|w| w.len() > 1 && w.chars().all(|c| c.is_ascii_alphabetic())) {
            return self.push_path(line);
        }
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let word = word.to_ascii_lowercase();
        if word == "path" || word == "d" {
            return self.push_path(rest);
        }
        if word == "pen" {
            self.items.push(Item::Pen(parse_pen(rest)?));
            return Ok(());
        }
        let n = numbers(rest)?;
        let need = |k: usize| -> Result<()> {
            if n.len() < k { bail!("{word} needs {k} numbers, got {}", n.len()) } else { Ok(()) }
        };
        let pairs = |n: &[f64]| -> Result<Vec<Pt>> {
            if n.len() < 4 || !n.len().is_multiple_of(2) {
                bail!("{word} needs x y pairs (at least two points)");
            }
            Ok(n.chunks(2).map(|c| (c[0], c[1])).collect())
        };
        match word.as_str() {
            "view" | "viewbox" | "size" => {
                need(2)?;
                let (w, h) = if n.len() >= 4 { (n[2], n[3]) } else { (n[0], n[1]) };
                if !(w > 0.0 && h > 0.0) {
                    bail!("the view needs a positive width and height");
                }
                self.view = (w, h);
            }
            "line" => {
                need(4)?;
                self.push_poly(&pairs(&n[..4])?, false);
            }
            "polyline" | "lines" => self.push_poly(&pairs(&n)?, false),
            "polygon" => self.push_poly(&pairs(&n)?, true),
            "rect" | "square" => {
                need(4)?;
                let (x, y, w, h) = (n[0], n[1], n[2], n[3]);
                let r = n.get(4).copied().unwrap_or(0.0).clamp(0.0, w.abs().min(h.abs()) / 2.0);
                self.items.push(Item::Shape(rect_path(x, y, w, h, r)));
            }
            "circle" => {
                need(3)?;
                self.items.push(Item::Shape(ellipse_path((n[0], n[1]), n[2], n[2], 0.0, 2.0 * PI, true)));
            }
            "ellipse" | "oval" => {
                need(4)?;
                self.items.push(Item::Shape(ellipse_path((n[0], n[1]), n[2], n[3], 0.0, 2.0 * PI, true)));
            }
            "arc" => {
                need(5)?;
                // arc cx cy r a0 a1, or arc cx cy rx ry a0 a1.
                let (rx, ry, a0, a1) = if n.len() >= 6 { (n[2], n[3], n[4], n[5]) } else { (n[2], n[2], n[3], n[4]) };
                self.items.push(Item::Shape(ellipse_path((n[0], n[1]), rx, ry, a0.to_radians(), (a1 - a0).to_radians(), false)));
            }
            "dot" | "point" => {
                need(2)?;
                self.items.push(Item::Shape(SubPath { start: (n[0], n[1]), segs: Vec::new(), closed: false }));
            }
            "fill" | "bucket" => {
                need(2)?;
                // An optional colour after the point: "fill 500 500 yellow".
                let colour = rest.split_whitespace().nth(2).filter(|w| w.parse::<f64>().is_err());
                if let Some(c) = colour {
                    self.items.push(Item::Pen(Pen { color: Some(c.to_string()), ..Default::default() }));
                }
                self.items.push(Item::Fill((n[0], n[1])));
            }
            other => bail!("unknown command '{other}': use pen, M/L/C/Q/A… path data, line, polyline, polygon, rect, circle, ellipse, arc, dot, fill or view"),
        }
        Ok(())
    }

    fn push_poly(&mut self, pts: &[Pt], closed: bool) {
        let segs = pts[1..].iter().map(|&p| Seg::Line(p)).collect();
        self.items.push(Item::Shape(SubPath { start: pts[0], segs, closed }));
    }

    fn push_path(&mut self, data: &str) -> Result<()> {
        // A path line without its own M continues where the previous path line ended (models often split one
        // path over several lines).
        let data = match (data.trim_start().chars().next(), self.items.last()) {
            (Some(c), Some(Item::Shape(prev))) if !matches!(c, 'M' | 'm') => {
                let (x, y) = prev.end();
                format!("M {x} {y} {data}")
            }
            _ => data.to_string(),
        };
        let subs = parse_path(&data)?;
        if subs.is_empty() {
            bail!("empty path");
        }
        self.items.extend(subs.into_iter().map(Item::Shape));
        Ok(())
    }

    /// The plan in screen pixels: curves flattened to within `tolerance` px, strokes reordered (per pen) to keep
    /// pen-up travel short starting from `from`, and strokes longer than `max_len` px split.
    pub fn plan(&self, fit: Fit, tolerance: f64, max_len: f64, from: Pt) -> Result<Vec<Op>> {
        let tol = tolerance.max(0.05);
        let mut ops = Vec::new();
        let mut run: Vec<Vec<Pt>> = Vec::new();
        let mut at = from;
        let mut total = 0usize;
        let flush = |run: &mut Vec<Vec<Pt>>, ops: &mut Vec<Op>, at: &mut Pt| {
            for s in order(std::mem::take(run), *at) {
                if let Some(&last) = s.last() {
                    *at = last;
                }
                ops.extend(split(&s, max_len).into_iter().map(Op::Stroke));
            }
        };
        for item in &self.items {
            match item {
                Item::Pen(p) => {
                    flush(&mut run, &mut ops, &mut at);
                    ops.push(Op::Pen(p.clone()));
                }
                Item::Fill(p) => {
                    flush(&mut run, &mut ops, &mut at);
                    let q = fit.apply(*p);
                    ops.push(Op::Fill(q));
                    at = q;
                }
                Item::Shape(sp) => {
                    let pts = flatten(&transform(sp, fit), tol);
                    total += pts.len();
                    if total > MAX_POINTS {
                        bail!("the drawing is too detailed ({total}+ points); simplify it or raise the tolerance");
                    }
                    run.push(pts);
                }
            }
        }
        flush(&mut run, &mut ops, &mut at);
        Ok(ops)
    }
}

/// "pencil red 3", "color=#ff0000 size=5 tool=brush", "eraser 20".
fn parse_pen(s: &str) -> Result<Pen> {
    const TOOLS: &[&str] = &[
        "pencil", "crayon", "brush", "pinceau", "marker", "marqueur", "eraser", "gomme", "fill", "bucket", "airbrush",
        "aérographe", "calligraphy", "oil", "watercolor", "highlighter", "pen",
    ];
    let mut pen = Pen::default();
    for word in s.split_whitespace() {
        let (key, value) = match word.split_once('=') {
            Some((k, v)) => (Some(k.to_ascii_lowercase()), v),
            None => (None, word),
        };
        let v = value.trim_matches(['"', '\'', ',']);
        match key.as_deref() {
            Some("tool") => pen.tool = Some(v.to_lowercase()),
            Some("color" | "colour" | "couleur") => pen.color = Some(v.to_lowercase()),
            Some("size" | "width" | "taille") => pen.size = Some(v.trim_end_matches("px").parse().map_err(|_| anyhow!("bad pen size '{v}'"))?),
            Some(k) => bail!("unknown pen setting '{k}': use tool, color or size"),
            None => {
                if let Ok(n) = v.trim_end_matches("px").parse::<f64>() {
                    pen.size = Some(n);
                } else if TOOLS.contains(&v.to_lowercase().as_str()) {
                    pen.tool = Some(v.to_lowercase());
                } else {
                    pen.color = Some(v.to_lowercase());
                }
            }
        }
    }
    if let Some(s) = pen.size
        && !(s > 0.0 && s < 500.0)
    {
        bail!("pen size {s} is out of range");
    }
    Ok(pen)
}

/// Numbers in "10, 20 30.5 -4e1".
fn numbers(s: &str) -> Result<Vec<f64>> {
    let mut lex = Lexer::new(s);
    let mut out = Vec::new();
    loop {
        lex.skip_separators();
        if lex.done() {
            return Ok(out);
        }
        match lex.number() {
            Some(n) => out.push(n),
            None => {
                // Trailing words are allowed (a colour after "fill x y").
                if lex.rest().chars().next().is_some_and(|c| c.is_alphabetic() || c == '#') {
                    return Ok(out);
                }
                bail!("expected a number at \"{}\"", foxy_core::clip(lex.rest(), 20));
            }
        }
    }
}

/// A rectangle (with rounded corners when `r` > 0) as a closed sub-path, clockwise from the top-left.
fn rect_path(x: f64, y: f64, w: f64, h: f64, r: f64) -> SubPath {
    if r <= 0.0 {
        let segs = vec![Seg::Line((x + w, y)), Seg::Line((x + w, y + h)), Seg::Line((x, y + h)), Seg::Line((x, y))];
        return SubPath { start: (x, y), segs, closed: true };
    }
    let arc = |cx: f64, cy: f64, t0: f64| Seg::Arc { c: (cx, cy), rx: r, ry: r, phi: 0.0, t0, dt: PI / 2.0 };
    let segs = vec![
        Seg::Line((x + w - r, y)),
        arc(x + w - r, y + r, -PI / 2.0),
        Seg::Line((x + w, y + h - r)),
        arc(x + w - r, y + h - r, 0.0),
        Seg::Line((x + r, y + h)),
        arc(x + r, y + h - r, PI / 2.0),
        Seg::Line((x, y + r)),
        arc(x + r, y + r, PI),
    ];
    SubPath { start: (x + r, y), segs, closed: true }
}

/// An ellipse arc from angle `t0` sweeping `dt` (radians, clockwise on screen).
fn ellipse_path(c: Pt, rx: f64, ry: f64, t0: f64, dt: f64, closed: bool) -> SubPath {
    let start = (c.0 + rx * t0.cos(), c.1 + ry * t0.sin());
    SubPath { start, segs: vec![Seg::Arc { c, rx: rx.abs(), ry: ry.abs(), phi: 0.0, t0, dt }], closed }
}

struct Lexer<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Lexer<'a> {
    fn new(s: &'a str) -> Self {
        Lexer { s, i: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    fn skip_separators(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() || c == ',' {
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// An SVG number: [+-]digits[.digits][e[+-]digits], or .5; "10-5" is two numbers, "0.5.5" too.
    fn number(&mut self) -> Option<f64> {
        let b = self.s.as_bytes();
        let start = self.i;
        let mut j = self.i;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let digits = |j: &mut usize| {
            let s = *j;
            while *j < b.len() && b[*j].is_ascii_digit() {
                *j += 1;
            }
            *j > s
        };
        let int = digits(&mut j);
        let mut frac = false;
        if j < b.len() && b[j] == b'.' {
            let mut k = j + 1;
            frac = digits(&mut k);
            if frac || int {
                j = k;
            }
        }
        if !int && !frac {
            return None;
        }
        if j < b.len() && (b[j] == b'e' || b[j] == b'E') {
            let mut k = j + 1;
            if k < b.len() && (b[k] == b'+' || b[k] == b'-') {
                k += 1;
            }
            if digits(&mut k) {
                j = k;
            }
        }
        let v = self.s[start..j].parse().ok()?;
        self.i = j;
        Some(v)
    }

    /// An arc flag: a single 0 or 1 (SVG allows "a10 10 0 0110 10" with flags packed together).
    fn flag(&mut self) -> Option<bool> {
        self.skip_separators();
        let c = self.peek()?;
        let v = match c {
            '0' => false,
            '1' => true,
            _ => return None,
        };
        self.i += 1;
        Some(v)
    }
}

/// Parses SVG path data into sub-paths (absolute coordinates).
fn parse_path(data: &str) -> Result<Vec<SubPath>> {
    let mut lex = Lexer::new(data);
    let mut subs: Vec<SubPath> = Vec::new();
    let mut cur: Option<SubPath> = None;
    let mut pos: Pt = (0.0, 0.0);
    let mut start: Pt = (0.0, 0.0);
    // The last control point, for S and T reflections.
    let mut last_cubic: Option<Pt> = None;
    let mut last_quad: Option<Pt> = None;
    let mut cmd: Option<char> = None;
    let num = |lex: &mut Lexer, what: char| -> Result<f64> {
        lex.skip_separators();
        lex.number().ok_or_else(|| anyhow!("'{what}' expects a number at \"{}\"", foxy_core::clip(lex.rest(), 20)))
    };
    loop {
        lex.skip_separators();
        if lex.done() {
            break;
        }
        let c = lex.peek().unwrap_or(' ');
        if c.is_ascii_alphabetic() {
            if !"MmLlHhVvCcSsQqTtAaZz".contains(c) {
                bail!("unknown path command '{c}'");
            }
            lex.i += 1;
            if subs.is_empty() && cur.is_none() && !matches!(c, 'M' | 'm') && pos == (0.0, 0.0) {
                bail!("path data must start with M");
            }
            cmd = Some(c);
        } else if cmd.is_none() {
            bail!("path data must start with M");
        } else if matches!(cmd, Some('Z' | 'z')) {
            bail!("a number after Z");
        }
        let Some(k) = cmd else { bail!("path data must start with M") };
        let rel = k.is_ascii_lowercase();
        let base = if rel { pos } else { (0.0, 0.0) };
        let pt = |lex: &mut Lexer| -> Result<Pt> { Ok((num(lex, k)? + base.0, num(lex, k)? + base.1)) };
        let seg = match k.to_ascii_uppercase() {
            'M' => {
                let p = pt(&mut lex)?;
                if let Some(s) = cur.take() {
                    subs.push(s);
                }
                cur = Some(SubPath { start: p, segs: Vec::new(), closed: false });
                pos = p;
                start = p;
                // Further pairs after M are line-tos.
                cmd = Some(if rel { 'l' } else { 'L' });
                last_cubic = None;
                last_quad = None;
                continue;
            }
            'L' => Seg::Line(pt(&mut lex)?),
            'H' => Seg::Line((num(&mut lex, k)? + base.0, pos.1)),
            'V' => Seg::Line((pos.0, num(&mut lex, k)? + base.1)),
            'C' => Seg::Cubic(pt(&mut lex)?, pt(&mut lex)?, pt(&mut lex)?),
            'S' => {
                let c1 = last_cubic.map_or(pos, |c| (2.0 * pos.0 - c.0, 2.0 * pos.1 - c.1));
                Seg::Cubic(c1, pt(&mut lex)?, pt(&mut lex)?)
            }
            'Q' => Seg::Quad(pt(&mut lex)?, pt(&mut lex)?),
            'T' => {
                let c = last_quad.map_or(pos, |c| (2.0 * pos.0 - c.0, 2.0 * pos.1 - c.1));
                Seg::Quad(c, pt(&mut lex)?)
            }
            'A' => {
                let rx = num(&mut lex, k)?;
                let ry = num(&mut lex, k)?;
                let rot = num(&mut lex, k)?;
                let large = lex.flag().ok_or_else(|| anyhow!("'{k}' expects a 0/1 large-arc flag"))?;
                let sweep = lex.flag().ok_or_else(|| anyhow!("'{k}' expects a 0/1 sweep flag"))?;
                let to = pt(&mut lex)?;
                endpoint_arc(pos, to, rx, ry, rot.to_radians(), large, sweep)
            }
            'Z' => {
                if let Some(mut s) = cur.take() {
                    s.closed = true;
                    subs.push(s);
                }
                pos = start;
                // A drawing command right after Z starts a new sub-path at the same point.
                cur = None;
                cmd = None;
                last_cubic = None;
                last_quad = None;
                continue;
            }
            _ => unreachable!(),
        };
        let end = seg_end(&seg);
        last_cubic = if let Seg::Cubic(_, c2, _) = seg { Some(c2) } else { None };
        last_quad = if let Seg::Quad(c, _) = seg { Some(c) } else { None };
        cur.get_or_insert_with(|| SubPath { start: pos, segs: Vec::new(), closed: false }).segs.push(seg);
        pos = end;
    }
    if let Some(s) = cur {
        subs.push(s);
    }
    Ok(subs)
}

fn seg_end(s: &Seg) -> Pt {
    match *s {
        Seg::Line(p) | Seg::Quad(_, p) | Seg::Cubic(_, _, p) => p,
        Seg::Arc { c, rx, ry, phi, t0, dt } => arc_point(c, rx, ry, phi, t0 + dt),
    }
}

fn arc_point(c: Pt, rx: f64, ry: f64, phi: f64, t: f64) -> Pt {
    let (x, y) = (rx * t.cos(), ry * t.sin());
    (c.0 + x * phi.cos() - y * phi.sin(), c.1 + x * phi.sin() + y * phi.cos())
}

/// SVG's endpoint arc (implementation notes F.6.5/F.6.6) to centre form. Degenerate radii give a line.
fn endpoint_arc(p1: Pt, p2: Pt, rx: f64, ry: f64, phi: f64, large: bool, sweep: bool) -> Seg {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx < 1e-9 || ry < 1e-9 || (p1.0 - p2.0).hypot(p1.1 - p2.1) < 1e-9 {
        return Seg::Line(p2);
    }
    let (cp, sp) = (phi.cos(), phi.sin());
    let (dx2, dy2) = ((p1.0 - p2.0) / 2.0, (p1.1 - p2.1) / 2.0);
    let x1 = cp * dx2 + sp * dy2;
    let y1 = -sp * dx2 + cp * dy2;
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = (rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1).max(0.0);
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut coef = if den > 0.0 { (num / den).sqrt() } else { 0.0 };
    if large == sweep {
        coef = -coef;
    }
    let cx1 = coef * rx * y1 / ry;
    let cy1 = -coef * ry * x1 / rx;
    let c = (cp * cx1 - sp * cy1 + (p1.0 + p2.0) / 2.0, sp * cx1 + cp * cy1 + (p1.1 + p2.1) / 2.0);
    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let t0 = angle(1.0, 0.0, (x1 - cx1) / rx, (y1 - cy1) / ry);
    let mut dt = angle((x1 - cx1) / rx, (y1 - cy1) / ry, (-x1 - cx1) / rx, (-y1 - cy1) / ry);
    if !sweep && dt > 0.0 {
        dt -= 2.0 * PI;
    } else if sweep && dt < 0.0 {
        dt += 2.0 * PI;
    }
    Seg::Arc { c, rx, ry, phi, t0, dt }
}

/// A sub-path in screen pixels. The fit is a uniform scale and a translation, so Bézier control points and arc
/// centres and radii map exactly.
fn transform(sp: &SubPath, fit: Fit) -> SubPath {
    let f = |p: Pt| fit.apply(p);
    let segs = sp
        .segs
        .iter()
        .map(|s| match *s {
            Seg::Line(p) => Seg::Line(f(p)),
            Seg::Quad(a, p) => Seg::Quad(f(a), f(p)),
            Seg::Cubic(a, b, p) => Seg::Cubic(f(a), f(b), f(p)),
            Seg::Arc { c, rx, ry, phi, t0, dt } => Seg::Arc { c: f(c), rx: rx * fit.scale, ry: ry * fit.scale, phi, t0, dt },
        })
        .collect();
    SubPath { start: f(sp.start), segs, closed: sp.closed }
}

/// Distance from `p` to the segment a-b.
pub fn seg_dist(p: Pt, a: Pt, b: Pt) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

fn lerp(a: Pt, b: Pt, t: f64) -> Pt {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

/// Adds the points of a cubic Bézier (not its start) to `out`, subdividing until each piece is within `tol` of
/// its chord (control points no further than `tol` from it).
fn flatten_cubic(p0: Pt, p1: Pt, p2: Pt, p3: Pt, tol: f64, depth: u32, out: &mut Vec<Pt>) {
    if depth >= 16 || (seg_dist(p1, p0, p3) <= tol && seg_dist(p2, p0, p3) <= tol) {
        out.push(p3);
        return;
    }
    let (a, b, c) = (lerp(p0, p1, 0.5), lerp(p1, p2, 0.5), lerp(p2, p3, 0.5));
    let (d, e) = (lerp(a, b, 0.5), lerp(b, c, 0.5));
    let m = lerp(d, e, 0.5);
    flatten_cubic(p0, a, d, m, tol, depth + 1, out);
    flatten_cubic(m, e, c, p3, tol, depth + 1, out);
}

/// The polyline of a sub-path, within `tol` pixels of the true curve. A closed path ends on its start.
fn flatten(sp: &SubPath, tol: f64) -> Vec<Pt> {
    let mut out = vec![sp.start];
    let mut pos = sp.start;
    for s in &sp.segs {
        match *s {
            Seg::Line(p) => out.push(p),
            Seg::Quad(c, p) => {
                // A quadratic is a cubic with control points 2/3 of the way to its control point.
                let c1 = lerp(pos, c, 2.0 / 3.0);
                let c2 = lerp(p, c, 2.0 / 3.0);
                flatten_cubic(pos, c1, c2, p, tol, 0, &mut out);
            }
            Seg::Cubic(a, b, p) => flatten_cubic(pos, a, b, p, tol, 0, &mut out),
            Seg::Arc { c, rx, ry, phi, t0, dt } => {
                // The chord of an angle step θ on radius r strays r·(1 - cos(θ/2)) from the arc.
                let r = rx.max(ry).max(1e-9);
                let step = if tol >= r { PI / 2.0 } else { 2.0 * (1.0 - tol / r).acos() };
                let n = ((dt.abs() / step.max(1e-3)).ceil() as usize).clamp(1, 4096);
                for i in 1..=n {
                    out.push(arc_point(c, rx, ry, phi, t0 + dt * i as f64 / n as f64));
                }
            }
        }
        pos = seg_end(s);
    }
    if sp.closed && out.len() > 1 && out.last() != Some(&sp.start) {
        out.push(sp.start);
    }
    dedup(out)
}

/// Drops points closer than a hundredth of a pixel to the previous one.
fn dedup(pts: Vec<Pt>) -> Vec<Pt> {
    let mut out: Vec<Pt> = Vec::with_capacity(pts.len());
    for p in pts {
        if out.last().is_none_or(|q: &Pt| (p.0 - q.0).hypot(p.1 - q.1) > 0.01) {
            out.push(p);
        }
    }
    out
}

fn dist(a: Pt, b: Pt) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn is_closed(s: &[Pt]) -> bool {
    s.len() > 2 && dist(s[0], s[s.len() - 1]) < 0.5
}

/// Greedy nearest-neighbour ordering from `from`: each next stroke is the one whose nearest entry point is
/// closest. Open strokes may be drawn backwards; closed ones may start at any of their vertices (rotated).
pub fn order(strokes: Vec<Vec<Pt>>, from: Pt) -> Vec<Vec<Pt>> {
    let mut left: Vec<Vec<Pt>> = strokes.into_iter().filter(|s| !s.is_empty()).collect();
    let mut out = Vec::with_capacity(left.len());
    let mut at = from;
    while !left.is_empty() {
        // (index, distance, how): how = 0 forward, 1 reversed, 2+k rotate a closed stroke to vertex k.
        let mut best = (0usize, f64::MAX, 0usize);
        for (i, s) in left.iter().enumerate() {
            if is_closed(s) {
                for (k, &p) in s[..s.len() - 1].iter().enumerate() {
                    let d = dist(at, p);
                    if d < best.1 {
                        best = (i, d, 2 + k);
                    }
                }
            } else {
                for (how, p) in [(0, s[0]), (1, s[s.len() - 1])] {
                    let d = dist(at, p);
                    if d < best.1 {
                        best = (i, d, how);
                    }
                }
            }
        }
        let mut s = left.swap_remove(best.0);
        match best.2 {
            0 => {}
            1 => s.reverse(),
            k => {
                let k = k - 2;
                let mut ring: Vec<Pt> = s[k..s.len() - 1].to_vec();
                ring.extend_from_slice(&s[..=k]);
                s = ring;
            }
        }
        at = *s.last().expect("not empty");
        out.push(s);
    }
    out
}

/// Pen-up distance to draw `strokes` in order from `from`.
pub fn travel(strokes: &[Vec<Pt>], from: Pt) -> f64 {
    let mut at = from;
    let mut sum = 0.0;
    for s in strokes {
        sum += dist(at, s[0]);
        at = s[s.len() - 1];
    }
    sum
}

/// Length of a polyline.
pub fn length(s: &[Pt]) -> f64 {
    s.windows(2).map(|w| dist(w[0], w[1])).sum()
}

/// Splits a stroke into pieces of at most `max_len` pixels; each piece starts where the previous one ended.
pub fn split(s: &[Pt], max_len: f64) -> Vec<Vec<Pt>> {
    if s.len() < 2 || max_len.is_nan() || max_len <= 0.0 || length(s) <= max_len {
        return vec![s.to_vec()];
    }
    let mut out = Vec::new();
    let mut piece = vec![s[0]];
    let mut len = 0.0;
    for w in s.windows(2) {
        let (mut a, b) = (w[0], w[1]);
        let mut d = dist(a, b);
        while len + d > max_len {
            let t = (max_len - len) / d;
            let cut = lerp(a, b, t);
            piece.push(cut);
            out.push(std::mem::replace(&mut piece, vec![cut]));
            len = 0.0;
            a = cut;
            d = dist(a, b);
        }
        piece.push(b);
        len += d;
    }
    if piece.len() > 1 {
        out.push(piece);
    }
    out
}

/// Points along a polyline no more than `step` pixels apart (the corners kept exactly), so apps that sample
/// the pointer see a continuous stroke.
pub fn densify(s: &[Pt], step: f64) -> Vec<Pt> {
    let Some(&first) = s.first() else { return Vec::new() };
    let mut out = vec![first];
    for w in s.windows(2) {
        let n = (dist(w[0], w[1]) / step.max(0.5)).ceil().max(1.0) as usize;
        for i in 1..=n {
            out.push(lerp(w[0], w[1], i as f64 / n as f64));
        }
    }
    out
}

/// Screen pixels of a stroke: rounded, consecutive repeats removed.
pub fn pixels(s: &[Pt]) -> Vec<(i32, i32)> {
    let mut out: Vec<(i32, i32)> = Vec::with_capacity(s.len());
    for p in s {
        let q = (p.0.round() as i32, p.1.round() as i32);
        if out.last() != Some(&q) {
            out.push(q);
        }
    }
    out
}

/// A one-bit image: true where ink is.
#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    pub w: usize,
    pub h: usize,
    pub bits: Vec<bool>,
}

impl Mask {
    pub fn new(w: usize, h: usize) -> Mask {
        Mask { w, h, bits: vec![false; w * h] }
    }

    pub fn get(&self, x: i64, y: i64) -> bool {
        x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h && self.bits[y as usize * self.w + x as usize]
    }

    pub fn count(&self) -> usize {
        self.bits.iter().filter(|&&b| b).count()
    }

    /// Every pixel within `r` pixels of an inked one.
    pub fn dilate(&self, r: usize) -> Mask {
        if r == 0 {
            return self.clone();
        }
        let r = r as i64;
        // Separable square dilation (two passes) then trimmed to a disc would cost more; a square is fine here.
        let mut rows = Mask::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                let (lo, hi) = ((x as i64 - r).max(0), (x as i64 + r).min(self.w as i64 - 1));
                rows.bits[y * self.w + x] = (lo..=hi).any(|xx| self.bits[y * self.w + xx as usize]);
            }
        }
        let mut out = Mask::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                let (lo, hi) = ((y as i64 - r).max(0), (y as i64 + r).min(self.h as i64 - 1));
                out.bits[y * self.w + x] = (lo..=hi).any(|yy| rows.bits[yy as usize * self.w + x]);
            }
        }
        out
    }
}

/// The strokes as a mask of `w` x `h` pixels whose top-left is the screen point `origin`, `width` pixels thick.
pub fn rasterize(strokes: &[Vec<Pt>], origin: Pt, w: usize, h: usize, width: f64) -> Mask {
    let mut m = Mask::new(w, h);
    let r = (width / 2.0).max(0.5);
    for s in strokes {
        let local: Vec<Pt> = s.iter().map(|p| (p.0 - origin.0, p.1 - origin.1)).collect();
        let segs: Vec<(Pt, Pt)> = if local.len() == 1 { vec![(local[0], local[0])] } else { local.windows(2).map(|w| (w[0], w[1])).collect() };
        for (a, b) in segs {
            let x0 = (a.0.min(b.0) - r).floor().max(0.0) as usize;
            let y0 = (a.1.min(b.1) - r).floor().max(0.0) as usize;
            let x1 = ((a.0.max(b.0) + r).ceil().max(0.0) as usize).min(w.saturating_sub(1));
            let y1 = ((a.1.max(b.1) + r).ceil().max(0.0) as usize).min(h.saturating_sub(1));
            for y in y0..=y1 {
                for x in x0..=x1 {
                    if seg_dist((x as f64 + 0.5, y as f64 + 0.5), a, b) <= r {
                        m.bits[y * w + x] = true;
                    }
                }
            }
        }
    }
    m
}

/// How well what is on the canvas matches what was meant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Score {
    /// Share of the intended ink found on the canvas (within the tolerance).
    pub recall: f64,
    /// Share of the new ink on the canvas that is where it was meant to be (within the tolerance).
    pub precision: f64,
    /// Intersection over union of both masks, each widened by the tolerance.
    pub iou: f64,
}

impl Score {
    /// Good enough to call the drawing verified.
    pub fn verified(&self) -> bool {
        self.recall >= 0.85 && self.precision >= 0.75
    }
}

/// Compares the intended mask with the drawn one, allowing `tolerance` pixels of offset (pen widths differ
/// between apps, and antialiasing blurs edges).
pub fn score(intended: &Mask, drawn: &Mask, tolerance: usize) -> Score {
    let (wi, wd) = (intended.dilate(tolerance), drawn.dilate(tolerance));
    let pair = |a: &Mask, b: &Mask| {
        let n = a.count();
        if n == 0 { 1.0 } else { a.bits.iter().zip(&b.bits).filter(|(x, y)| **x && **y).count() as f64 / n as f64 }
    };
    let inter = wi.bits.iter().zip(&wd.bits).filter(|(a, b)| **a && **b).count();
    let union = wi.bits.iter().zip(&wd.bits).filter(|(a, b)| **a || **b).count();
    Score {
        recall: pair(intended, &wd),
        precision: pair(drawn, &wi),
        iou: if union == 0 { 1.0 } else { inter as f64 / union as f64 },
    }
}

/// The pixels that changed between two BGRA captures of the same area (any channel by more than `threshold`).
pub fn changed(before: &[u8], after: &[u8], w: usize, h: usize, threshold: u8) -> Mask {
    let mut m = Mask::new(w, h);
    for i in 0..(w * h).min(before.len() / 4).min(after.len() / 4) {
        let (a, b) = (&before[i * 4..i * 4 + 3], &after[i * 4..i * 4 + 3]);
        m.bits[i] = a.iter().zip(b).any(|(x, y)| x.abs_diff(*y) > threshold);
    }
    m
}

/// The largest empty drawing surface in a BGRA capture of `w` x `h` pixels: the biggest axis-aligned rectangle of
/// one plain colour (Paint's white image, a whiteboard, a blank canvas), found on a grid of `cell`-pixel cells
/// (a cell is plain when its corners and centre all match the surface colour). The surface colour is the most
/// common plain cell colour. Returns (x, y, w, h) in pixels, None when nothing plain is at least 4 x 4 cells.
pub fn plain_area(bgra: &[u8], w: usize, h: usize, cell: usize) -> Option<(usize, usize, usize, usize)> {
    let cell = cell.max(2);
    let (cols, rows) = (w / cell, h / cell);
    if cols < 4 || rows < 4 || bgra.len() < w * h * 4 {
        return None;
    }
    let px = |x: usize, y: usize| {
        let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
        (bgra[i], bgra[i + 1], bgra[i + 2])
    };
    let near = |a: (u8, u8, u8), b: (u8, u8, u8)| a.0.abs_diff(b.0) <= 6 && a.1.abs_diff(b.1) <= 6 && a.2.abs_diff(b.2) <= 6;
    // Each cell's colour when it is plain.
    let mut colour: Vec<Option<(u8, u8, u8)>> = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        for c in 0..cols {
            let (x0, y0) = (c * cell, r * cell);
            let centre = px(x0 + cell / 2, y0 + cell / 2);
            let corners = [px(x0, y0), px(x0 + cell - 1, y0), px(x0, y0 + cell - 1), px(x0 + cell - 1, y0 + cell - 1)];
            colour.push(corners.iter().all(|&k| near(k, centre)).then_some(centre));
        }
    }
    // Candidate surface colours: the most common plain colours (quantised so antialiasing noise doesn't split
    // them). The surface is the largest plain rectangle of any of them: a white canvas beats the grey frame
    // around it even when the frame has more cells in total.
    let mut counts: std::collections::HashMap<(u8, u8, u8), usize> = std::collections::HashMap::new();
    for k in colour.iter().flatten() {
        *counts.entry((k.0 >> 3, k.1 >> 3, k.2 >> 3)).or_default() += 1;
    }
    let mut keys: Vec<((u8, u8, u8), usize)> = counts.into_iter().collect();
    keys.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    let mut best = (0usize, 0usize, 0usize, 0usize, 0usize); // area, col, row, cols, rows
    for &(key, _) in keys.iter().take(3) {
        let plain: Vec<bool> = colour.iter().map(|k| k.is_some_and(|k| (k.0 >> 3, k.1 >> 3, k.2 >> 3) == key)).collect();
        let found = largest_rect(&plain, cols, rows);
        if found.0 > best.0 {
            best = found;
        }
    }
    let (_, c, r, cw, rh) = best;
    (cw >= 4 && rh >= 4).then_some((c * cell, r * cell, cw * cell, rh * cell))
}

/// The largest rectangle of true cells in a `cols` x `rows` grid: (area, col, row, cols, rows). A histogram of
/// true cells above each cell, then the best rectangle under each row's histogram.
fn largest_rect(cells: &[bool], cols: usize, rows: usize) -> (usize, usize, usize, usize, usize) {
    let mut heights = vec![0usize; cols];
    let mut best = (0, 0, 0, 0, 0);
    for r in 0..rows {
        for c in 0..cols {
            heights[c] = if cells[r * cols + c] { heights[c] + 1 } else { 0 };
        }
        let mut stack: Vec<usize> = Vec::new();
        for c in 0..=cols {
            let hc = if c < cols { heights[c] } else { 0 };
            while let Some(&top) = stack.last() {
                if heights[top] <= hc {
                    break;
                }
                stack.pop();
                let left = stack.last().map_or(0, |&l| l + 1);
                let (width, height) = (c - left, heights[top]);
                if width * height > best.0 {
                    best = (width * height, left, r + 1 - height, width, height);
                }
            }
            stack.push(c);
        }
    }
    best
}

/// How fast strokes are played back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speed {
    /// Longest move between two pointer events while the button is down.
    pub step_px: f64,
    /// Time between pointer events.
    pub step_ms: u64,
    /// Pause after pressing and before releasing, so the app registers both.
    pub settle_ms: u64,
}

impl Speed {
    /// "fast", "normal" (default) or "slow".
    pub fn named(name: &str) -> Speed {
        match name.trim().to_ascii_lowercase().as_str() {
            "fast" | "quick" => Speed { step_px: 14.0, step_ms: 2, settle_ms: 8 },
            "slow" | "careful" => Speed { step_px: 4.0, step_ms: 7, settle_ms: 30 },
            _ => Speed { step_px: 8.0, step_ms: 3, settle_ms: 15 },
        }
    }

    /// Roughly how long the strokes take, in milliseconds.
    pub fn estimate_ms(&self, strokes: &[Vec<Pt>]) -> u64 {
        strokes.iter().map(|s| 2 * self.settle_ms + 4 + (length(s) / self.step_px).ceil() as u64 * self.step_ms).sum()
    }
}

/// Points of a drag from `from` through `via` to `to`, timed slow-fast-slow: (point, ms after the press).
/// Total time grows with the length (`ms_per_px`) within `min_ms..=max_ms`; one point every `step_ms`.
pub fn drag_timeline(points: &[Pt], min_ms: f64, max_ms: f64, ms_per_px: f64, step_ms: f64) -> Vec<(Pt, f64)> {
    let total_len = length(points);
    if points.len() < 2 || total_len < 0.5 {
        return points.last().map(|&p| vec![(p, 0.0)]).unwrap_or_default();
    }
    let total = (min_ms + total_len * ms_per_px).clamp(min_ms, max_ms.max(min_ms));
    let n = (total / step_ms.max(1.0)).ceil().max(2.0) as usize;
    // Cumulative lengths to walk the polyline by arc length.
    let mut cum = vec![0.0];
    for w in points.windows(2) {
        cum.push(cum.last().copied().unwrap_or(0.0) + dist(w[0], w[1]));
    }
    let at = |d: f64| -> Pt {
        let i = cum.partition_point(|&c| c < d).clamp(1, points.len() - 1);
        let seg = cum[i] - cum[i - 1];
        let t = if seg > 0.0 { (d - cum[i - 1]) / seg } else { 1.0 };
        lerp(points[i - 1], points[i], t.clamp(0.0, 1.0))
    };
    (1..=n)
        .map(|i| {
            let s = i as f64 / n as f64;
            let eased = if s < 0.5 { 4.0 * s * s * s } else { 1.0 - (-2.0 * s + 2.0).powi(3) / 2.0 };
            (if i == n { points[points.len() - 1] } else { at(eased * total_len) }, s * total)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_line_without_m_continues_the_previous_one() {
        let d = Drawing::parse("M 0 0 L 100 0\nL 100 100\nA 50 50 0 0 1 0 100").unwrap();
        let ops = d.plan(Fit::new(DEFAULT_VIEW, (0.0, 0.0, 1000.0, 1000.0), 0.0), 0.5, 1e9, (0.0, 0.0)).unwrap();
        let strokes: Vec<&Vec<Pt>> = ops.iter().filter_map(|o| if let Op::Stroke(s) = o { Some(s) } else { None }).collect();
        assert_eq!(strokes.len(), 3);
        assert!(strokes.iter().any(|s| close(s[0], (100.0, 0.0)) && close(*s.last().unwrap(), (100.0, 100.0))), "{strokes:?}");
        assert!(strokes.iter().any(|s| close(s[0], (100.0, 100.0)) && close(*s.last().unwrap(), (0.0, 100.0))));
        assert!(Drawing::parse("L 10 10").is_err(), "the first path still needs its M");
    }

    #[test]
    fn the_plain_canvas_is_found_among_toolbars() {
        // 200 x 120: a grey frame, a busy toolbar strip on top, a white canvas at (40, 40) 120 x 60.
        let (w, h) = (200, 120);
        let mut img = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let c = if y < 20 {
                    ((x * 37 + y * 11) % 255) as u8
                } else if (40..100).contains(&y) && (40..160).contains(&x) {
                    255
                } else {
                    200
                };
                img[i..i + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }
        // Grey has more cells, but the white canvas is the largest plain rectangle.
        assert_eq!(plain_area(&img, w, h, 4), Some((40, 40, 120, 60)));
        // A canvas that fills most of the window, with a stroke drawn on it already.
        let (w2, h2) = (200, 120);
        let mut img2 = vec![0u8; w2 * h2 * 4];
        for y in 0..h2 {
            for x in 0..w2 {
                let i = (y * w2 + x) * 4;
                let c = if y < 16 {
                    ((x * 37 + y * 11) % 255) as u8
                } else if (20..196).contains(&x) && (24..116).contains(&y) {
                    if y == 30 && (60..80).contains(&x) { 0 } else { 255 }
                } else {
                    120
                };
                img2[i..i + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }
        let (x, y, cw, ch) = plain_area(&img2, w2, h2, 4).unwrap();
        assert!(x >= 20 && y >= 24 && x + cw <= 196 && y + ch <= 116, "inside the white canvas: {:?}", (x, y, cw, ch));
        assert!(cw * ch >= 168 * 80, "and most of it: {:?}", (x, y, cw, ch));
        assert_eq!(plain_area(&img2[..64], 4, 4, 4), None, "too small");
    }

    fn close(a: Pt, b: Pt) -> bool {
        dist(a, b) < 1e-6
    }

    #[test]
    fn numbers_follow_svg_rules() {
        assert_eq!(numbers("10,20 -3.5e1 .5.5 1-2").unwrap(), vec![10.0, 20.0, -35.0, 0.5, 0.5, 1.0, -2.0]);
        assert_eq!(numbers("10 20 yellow").unwrap(), vec![10.0, 20.0]);
        assert!(numbers("10 * 3").is_err());
    }

    #[test]
    fn parses_absolute_and_relative_path_commands() {
        let subs = parse_path("M10 10 L 20 10 h10 v10 H 10 V 10 z m 5 5 l 1 1").unwrap();
        assert_eq!(subs.len(), 2);
        assert!(subs[0].closed);
        let ends: Vec<Pt> = subs[0].segs.iter().map(seg_end).collect();
        assert_eq!(ends, vec![(20.0, 10.0), (30.0, 10.0), (30.0, 20.0), (10.0, 20.0), (10.0, 10.0)]);
        // After z the current point is the sub-path start: m 5 5 is relative to (10, 10).
        assert_eq!(subs[1].start, (15.0, 15.0));
        assert_eq!(seg_end(&subs[1].segs[0]), (16.0, 16.0));
        // Extra pairs after M are lines.
        let s = parse_path("M0 0 10 0 10 10").unwrap();
        assert_eq!(s[0].segs, vec![Seg::Line((10.0, 0.0)), Seg::Line((10.0, 10.0))]);
    }

    #[test]
    fn smooth_curves_reflect_their_control_points() {
        let s = parse_path("M0 0 C 0 10 10 10 10 0 S 20 -10 20 0 Q 25 10 30 0 T 40 0").unwrap();
        assert_eq!(s[0].segs[1], Seg::Cubic((10.0, -10.0), (20.0, -10.0), (20.0, 0.0)));
        assert_eq!(s[0].segs[3], Seg::Quad((35.0, -10.0), (40.0, 0.0)));
    }

    #[test]
    fn arcs_convert_to_centre_form() {
        // A half circle of radius 50 from (0,0) to (100,0), sweeping clockwise on screen (through y = -50 ... no: sweep=1
        // goes through positive angles, i.e. down on screen).
        let s = parse_path("M0 0 A 50 50 0 0 1 100 0").unwrap();
        let Seg::Arc { c, rx, ry, dt, .. } = s[0].segs[0] else { panic!("an arc") };
        assert!(close(c, (50.0, 0.0)) && (rx - 50.0).abs() < 1e-9 && (ry - 50.0).abs() < 1e-9);
        assert!((dt.abs() - PI).abs() < 1e-9);
        let pts = flatten(&s[0], 0.25);
        assert!(close(*pts.last().unwrap(), (100.0, 0.0)));
        assert!(pts.iter().all(|p| (dist(*p, (50.0, 0.0)) - 50.0).abs() < 0.3), "on the circle");
        // Packed flags: "a10 10 0 0110 10" = rx 10, ry 10, rot 0, large 0, sweep 1, to (10, 10).
        let s = parse_path("M0 0a10 10 0 0110 10").unwrap();
        assert!(close(seg_end(&s[0].segs[0]), (10.0, 10.0)));
        // Radii too small are scaled up to reach the end point.
        let s = parse_path("M0 0 A 1 1 0 0 1 100 0").unwrap();
        let Seg::Arc { rx, .. } = s[0].segs[0] else { panic!() };
        assert!((rx - 50.0).abs() < 1e-6);
    }

    #[test]
    fn bad_paths_are_explained() {
        assert!(parse_path("L 10 10").unwrap_err().to_string().contains("start with M"));
        assert!(parse_path("M 0 0 X 3").unwrap_err().to_string().contains("unknown path command 'X'"));
        assert!(parse_path("M 0 0 C 1 2 3").is_err());
    }

    #[test]
    fn flattening_meets_the_tolerance() {
        let s = parse_path("M 0 0 C 0 300 300 300 300 0").unwrap();
        for tol in [2.0, 0.5, 0.1] {
            let pts = flatten(&s[0], tol);
            // Every true curve point is within tol (+ a hair) of the polyline.
            for i in 0..=200 {
                let t = i as f64 / 200.0;
                let u = 1.0 - t;
                let p = (3.0 * u * t * t * 300.0 + t * t * t * 300.0, 3.0 * u * u * t * 300.0 + 3.0 * u * t * t * 300.0);
                let d = pts.windows(2).map(|w| seg_dist(p, w[0], w[1])).fold(f64::MAX, f64::min);
                assert!(d <= tol * 1.5 + 1e-6, "tol {tol}: off by {d}");
            }
        }
        let coarse = flatten(&s[0], 2.0).len();
        let fine = flatten(&s[0], 0.1).len();
        assert!(fine > 2 * coarse, "finer tolerance, more points: {coarse} vs {fine}");
        // A circle of radius 100 at 0.5 px: chord error bound holds, and it closes.
        let c = ellipse_path((0.0, 0.0), 100.0, 100.0, 0.0, 2.0 * PI, true);
        let pts = flatten(&c, 0.5);
        assert!(close(pts[0], *pts.last().unwrap()));
        for w in pts.windows(2) {
            let mid = lerp(w[0], w[1], 0.5);
            assert!(100.0 - dist(mid, (0.0, 0.0)) <= 0.5 + 1e-9);
        }
    }

    #[test]
    fn fit_keeps_aspect_and_centres() {
        let f = Fit::new((1000.0, 1000.0), (100.0, 50.0, 800.0, 400.0), 10.0);
        assert!((f.scale - 0.38).abs() < 1e-9, "the short side limits the scale");
        assert!(close(f.apply((0.0, 0.0)), (100.0 + 10.0 + (780.0 - 380.0) / 2.0, 60.0)));
        assert!(close(f.apply((1000.0, 1000.0)), (100.0 + 10.0 + 200.0 + 380.0, 440.0)));
        assert!(close(f.invert(f.apply((123.0, 456.0))), (123.0, 456.0)));
        let wide = Fit::new((2000.0, 500.0), (0.0, 0.0, 1000.0, 1000.0), 0.0);
        assert!((wide.scale - 0.5).abs() < 1e-9 && close(wide.apply((0.0, 0.0)), (0.0, 375.0)));
        // A huge margin is capped so something is left.
        assert!(Fit::new((10.0, 10.0), (0.0, 0.0, 20.0, 20.0), 1000.0).scale > 0.0);
    }

    #[test]
    fn ordering_cuts_pen_up_travel() {
        // Four short strokes laid out so the written order zig-zags across the canvas.
        let s = |a: Pt, b: Pt| vec![a, b];
        let strokes = vec![
            s((0.0, 0.0), (10.0, 0.0)),
            s((1000.0, 0.0), (1010.0, 0.0)),
            s((20.0, 0.0), (30.0, 0.0)),
            s((990.0, 0.0), (980.0, 0.0)),
        ];
        let naive = travel(&strokes, (0.0, 0.0));
        let ordered = order(strokes.clone(), (0.0, 0.0));
        let better = travel(&ordered, (0.0, 0.0));
        assert!(better < naive / 2.0, "{better} vs {naive}");
        assert_eq!(ordered.len(), 4);
        // The fourth stroke was reversed to start at its nearer end (980).
        assert!(ordered.iter().any(|s| s[0] == (980.0, 0.0)));
        // A closed stroke is entered at its nearest vertex.
        let square = vec![(100.0, 100.0), (200.0, 100.0), (200.0, 200.0), (100.0, 200.0), (100.0, 100.0)];
        let o = order(vec![square], (210.0, 210.0));
        assert_eq!(o[0][0], (200.0, 200.0));
        assert_eq!(o[0].first(), o[0].last());
        assert_eq!(o[0].len(), 5);
    }

    #[test]
    fn long_strokes_split_without_gaps() {
        let s = vec![(0.0, 0.0), (1000.0, 0.0), (1000.0, 500.0)];
        let parts = split(&s, 400.0);
        assert_eq!(parts.len(), 4);
        for w in parts.windows(2) {
            assert!(close(*w[0].last().unwrap(), w[1][0]), "each piece starts where the last ended");
        }
        assert!(parts.iter().all(|p| length(p) <= 400.0 + 1e-6));
        assert!((parts.iter().map(|p| length(p)).sum::<f64>() - 1500.0).abs() < 1e-6);
        assert_eq!(split(&s, 5000.0).len(), 1);
    }

    #[test]
    fn densify_bounds_each_step() {
        let d = densify(&[(0.0, 0.0), (100.0, 0.0), (100.0, 30.0)], 8.0);
        assert!(d.windows(2).all(|w| dist(w[0], w[1]) <= 8.0 + 1e-9));
        assert!(d.contains(&(100.0, 0.0)), "corners are kept");
        assert_eq!(pixels(&[(0.2, 0.2), (0.4, 0.1), (1.0, 0.0)]), vec![(0, 0), (1, 0)]);
    }

    #[test]
    fn the_house_program_parses_and_plans() {
        let src = "view 1000 700\npen pencil black 3\nrect 300 350 400 300\nM 280 350 L 500 180 L 720 350\n\
                   rect 460 520 80 130; pen yellow; circle 850 130 60\nfill 850 130 yellow\npolyline 850 40 850 10";
        let d = Drawing::parse(src).unwrap();
        assert_eq!(d.view, (1000.0, 700.0));
        let fit = Fit::new(d.view, (0.0, 0.0, 1000.0, 700.0), 0.0);
        let ops = d.plan(fit, 0.5, 5000.0, (0.0, 0.0)).unwrap();
        let pens: Vec<&Pen> = ops.iter().filter_map(|o| if let Op::Pen(p) = o { Some(p) } else { None }).collect();
        assert_eq!(pens[0], &Pen { tool: Some("pencil".into()), color: Some("black".into()), size: Some(3.0) });
        assert_eq!(pens[1].color.as_deref(), Some("yellow"));
        assert_eq!(ops.iter().filter(|o| matches!(o, Op::Stroke(_))).count(), 5);
        assert!(ops.iter().any(|o| matches!(o, Op::Fill(p) if close(*p, (850.0, 130.0)))));
        // Pens and fills keep their place: the yellow pen comes after the house strokes.
        let first_yellow = ops.iter().position(|o| matches!(o, Op::Pen(p) if p.color.as_deref() == Some("yellow"))).unwrap();
        assert_eq!(ops[..first_yellow].iter().filter(|o| matches!(o, Op::Stroke(_))).count(), 3);
    }

    #[test]
    fn pens_parse_in_any_order() {
        assert_eq!(parse_pen("tool=brush color=#FF0000 size=5px").unwrap(), Pen { tool: Some("brush".into()), color: Some("#ff0000".into()), size: Some(5.0) });
        assert_eq!(parse_pen("12 rouge gomme").unwrap(), Pen { tool: Some("gomme".into()), color: Some("rouge".into()), size: Some(12.0) });
        assert!(parse_pen("size=-3").is_err());
        assert!(parse_pen("depth=3").is_err());
        assert_eq!(parse_color("#f80"), Some((255, 136, 0)));
        assert_eq!(parse_color("Rouge"), Some((237, 28, 36)));
        assert_eq!(parse_color("nope"), None);
    }

    #[test]
    fn drawings_report_their_mistakes() {
        assert!(Drawing::parse("pen red").unwrap_err().to_string().contains("nothing to draw"));
        assert!(Drawing::parse("circle 1 2").unwrap_err().to_string().contains("circle needs 3 numbers"));
        assert!(Drawing::parse("triangle 1 2 3").unwrap_err().to_string().contains("unknown command 'triangle'"));
        assert!(Drawing::parse("line 0 0 10 10\n// a comment\n# another").is_ok());
    }

    #[test]
    fn rasterizing_and_scoring_measure_overlap() {
        let a = vec![vec![(10.0, 50.0), (90.0, 50.0)]];
        let intended = rasterize(&a, (0.0, 0.0), 100, 100, 3.0);
        assert!(intended.get(50, 50) && !intended.get(50, 55));
        // The same line drawn 1 px lower: within a 2 px tolerance it is a match.
        let drawn = rasterize(&[vec![(10.0, 51.0), (90.0, 51.0)]], (0.0, 0.0), 100, 100, 3.0);
        let s = score(&intended, &drawn, 2);
        assert!(s.recall > 0.99 && s.precision > 0.99 && s.iou > 0.7 && s.verified(), "{s:?}");
        // A line somewhere else is not.
        let wrong = rasterize(&[vec![(50.0, 10.0), (50.0, 90.0)]], (0.0, 0.0), 100, 100, 3.0);
        let s = score(&intended, &wrong, 2);
        assert!(!s.verified() && s.iou < 0.2, "{s:?}");
        // Nothing drawn: no recall.
        assert_eq!(score(&intended, &Mask::new(100, 100), 2).recall, 0.0);
    }

    #[test]
    fn changed_pixels_are_found() {
        let before = vec![255u8; 4 * 4];
        let mut after = before.clone();
        after[4..8].copy_from_slice(&[0, 0, 0, 255]);
        let m = changed(&before, &after, 2, 2, 40);
        assert_eq!(m.bits, vec![false, true, false, false]);
    }

    #[test]
    fn drags_ease_in_and_out_and_land_exactly() {
        let tl = drag_timeline(&[(0.0, 0.0), (400.0, 0.0)], 120.0, 600.0, 0.5, 8.0);
        assert_eq!(tl.last().unwrap().0, (400.0, 0.0));
        assert!((tl.last().unwrap().1 - 320.0).abs() < 1e-9);
        assert!(tl.windows(2).all(|w| w[1].1 > w[0].1 && w[1].0.0 >= w[0].0.0 - 1e-9));
        let first = tl[0].0.0;
        let mid = tl[tl.len() / 2].0.0 - tl[tl.len() / 2 - 1].0.0;
        assert!(mid > 4.0 * first, "slow start, fast middle");
        // Through a waypoint.
        let via = drag_timeline(&[(0.0, 0.0), (100.0, 100.0), (200.0, 0.0)], 100.0, 400.0, 1.0, 5.0);
        assert!(via.iter().any(|(p, _)| p.1 > 90.0));
        assert_eq!(drag_timeline(&[(5.0, 5.0)], 100.0, 400.0, 1.0, 5.0), vec![((5.0, 5.0), 0.0)]);
    }

    #[test]
    fn speed_profiles_differ() {
        let (f, n, s) = (Speed::named("fast"), Speed::named("anything"), Speed::named("SLOW"));
        assert!(f.step_px > n.step_px && n.step_px > s.step_px);
        let strokes = vec![vec![(0.0, 0.0), (800.0, 0.0)]];
        assert!(f.estimate_ms(&strokes) < n.estimate_ms(&strokes) && n.estimate_ms(&strokes) < s.estimate_ms(&strokes));
    }
}
