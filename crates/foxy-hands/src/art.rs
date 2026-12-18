//! Foxy's art library and scenes: about 500 flat illustrations (Microsoft Fluent Emoji "Flat", MIT; names from
//! Unicode CLDR in English, French, German, Spanish and Arabic) that a short scene description composes into one
//! SVG, laid out by Foxy: sky and ground, things standing on the ground in depth rows, things in the sky above,
//! boats on the water, sizes from each picture's kind.
//!
//! ```text
//! sky sunset                    day, sunset, dawn, night, cloudy, storm, space, white, or #top #bottom
//! ground grass                  grass, garden, field, sand, beach, snow, road, city, lake, sea, dirt, none, or #hex
//! house                         a library picture, placed automatically (any of its names, in 5 languages)
//! 3 trees                       several
//! car red                       recoloured
//! cat at 40 85 size 18 flip     bottom-centre at 40% / 85% of the canvas, 18% of its height tall, mirrored
//! circle 50 50 10 #ffcc00       own shapes in % of the canvas: circle x y r, ellipse x y rx ry, rect x y w h,
//! path M10 80 Q50 60 90 80 #fff    path (d in % units, colour last)
//! svg <svg viewBox=…>…</svg>   an own picture, full canvas (or "svg at X Y size S <svg…>")
//! vivid / pastel / shiny        style: richer colours, softer colours, sparkles
//! ```
//! An edit starts with `edit` (or `same`): the previous scene of that canvas, plus these lines; `remove cat`
//! takes a picture out, and a new `sky` or `ground` line replaces the old one.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use anyhow::{Result, anyhow, bail};

use crate::picture;


/// A box (x0, y0, x1, y1).
pub type Bounds = (f64, f64, f64, f64);
/// A place on the canvas: x %, y %, size %.
type Spot = (f64, f64, f64);

/// The compressed library (see scripts/build-art-pack.py).
const PACK: &[u8] = include_bytes!("../assets/art.pack");

/// Where a picture belongs in a scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ground,
    Sky,
    Water,
    Item,
}

/// One picture of the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Art {
    pub key: String,
    pub kind: Kind,
    /// Default height in percent of the canvas height.
    pub size: f64,
    /// Names and keywords per language: en, fr, de, es, ar (the first of each is its name).
    pub names: [Vec<String>; 5],
    pub view: (f64, f64),
    /// The SVG's inner elements.
    pub body: String,
}

impl Art {
    /// The picture as a standalone SVG document.
    pub fn svg(&self) -> String {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {} {}">{}</svg>"#, self.view.0, self.view.1, self.body)
    }

    /// The box its ink covers, in its own units (x0, y0, x1, y1), measured once.
    pub fn content(&self) -> Bounds {
        static CACHE: OnceLock<Mutex<HashMap<String, Bounds>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(b) = cache.lock().ok().and_then(|c| c.get(&self.key).copied()) {
            return b;
        }
        let full = (0.0, 0.0, self.view.0, self.view.1);
        let b = picture::render_svg(&self.svg(), 128, 128)
            .ok()
            .and_then(|p| {
                let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
                for y in 0..p.h {
                    for x in 0..p.w {
                        if p.rgba[((y * p.w + x) * 4 + 3) as usize] > 24 {
                            x0 = x0.min(x);
                            y0 = y0.min(y);
                            x1 = x1.max(x + 1);
                            y1 = y1.max(y + 1);
                        }
                    }
                }
                let (sx, sy) = (self.view.0 / p.w as f64, self.view.1 / p.h as f64);
                (x1 > x0 && y1 > y0).then_some((x0 as f64 * sx, y0 as f64 * sy, x1 as f64 * sx, y1 as f64 * sy))
            })
            .unwrap_or(full);
        if let Ok(mut c) = cache.lock() {
            c.insert(self.key.clone(), b);
        }
        b
    }

    /// Width over height of its ink.
    pub fn aspect(&self) -> f64 {
        let (x0, y0, x1, y1) = self.content();
        ((x1 - x0) / (y1 - y0).max(1e-6)).clamp(0.1, 10.0)
    }
}

/// The whole library, unpacked on first use.
pub fn library() -> &'static [Art] {
    static LIB: OnceLock<Vec<Art>> = OnceLock::new();
    LIB.get_or_init(|| {
        let text = miniz_oxide::inflate::decompress_to_vec_zlib(PACK).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let mut out = Vec::new();
        let mut lines = text.lines();
        while let (Some(head), Some(body)) = (lines.next(), lines.next()) {
            let Some(head) = head.strip_prefix('@') else { continue };
            let f: Vec<&str> = head.split('|').collect();
            let (view, body) = body.split_once('|').unwrap_or(("32 32", body));
            let mut v = view.split_whitespace().filter_map(|n| n.parse::<f64>().ok());
            let names = |i: usize| -> Vec<String> { f.get(i).map(|s| s.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect()).unwrap_or_default() };
            out.push(Art {
                key: f[0].to_string(),
                kind: match f.get(1).copied() {
                    Some("g") => Kind::Ground,
                    Some("s") => Kind::Sky,
                    Some("w") => Kind::Water,
                    _ => Kind::Item,
                },
                size: f.get(2).and_then(|s| s.parse().ok()).unwrap_or(25.0),
                names: [names(3), names(4), names(5), names(6), names(7)],
                view: (v.next().unwrap_or(32.0), v.next().unwrap_or(32.0)),
                body: body.to_string(),
            });
        }
        out
    })
}

/// Lower case without accents, for matching names in any language.
pub fn fold(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ß' => 's',
            '’' | '\'' | '_' => ' ',
            '-' => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Singular guesses for a word ("trees" → "tree", "maisons" → "maison", "ponies" → "pony").
fn singulars(w: &str) -> Vec<String> {
    let mut out = vec![w.to_string()];
    if let Some(s) = w.strip_suffix("ies") {
        out.push(format!("{s}y"));
    }
    for suffix in ["es", "s", "x", "e", "n"] {
        if let Some(s) = w.strip_suffix(suffix)
            && s.chars().count() >= 3
        {
            out.push(s.to_string());
        }
    }
    out
}

/// Words that name a common picture better than the library's own keywords do.
const ALIASES: &[(&str, &str)] = &[
    ("car", "automobile"),
    ("voiture", "automobile"),
    ("auto", "automobile"),
    ("coche", "automobile"),
    ("tree", "deciduous-tree"),
    ("arbre", "deciduous-tree"),
    ("baum", "deciduous-tree"),
    ("arbol", "deciduous-tree"),
    ("pine", "evergreen-tree"),
    ("sapin", "evergreen-tree"),
    ("flower", "tulip"),
    ("fleur", "tulip"),
    ("blume", "tulip"),
    ("flor", "tulip"),
    ("cake", "birthday-cake"),
    ("gateau", "birthday-cake"),
    ("kuchen", "birthday-cake"),
    ("tarta", "birthday-cake"),
    ("pastel", "birthday-cake"),
    ("moon", "crescent-moon"),
    ("lune", "crescent-moon"),
    ("mond", "crescent-moon"),
    ("luna", "crescent-moon"),
    ("person", "person-standing"),
    ("man", "man-standing"),
    ("woman", "woman-standing"),
    ("people", "person-standing"),
    ("boat", "sailboat"),
    ("bateau", "sailboat"),
    ("boot", "sailboat"),
    ("barco", "sailboat"),
    ("plane", "airplane"),
    ("avion", "airplane"),
    ("flugzeug", "airplane"),
    ("bike", "bicycle"),
    ("velo", "bicycle"),
    ("fahrrad", "bicycle"),
    ("bicicleta", "bicycle"),
    ("star", "star"),
    ("etoile", "star"),
    ("heart", "red-heart"),
    ("coeur", "red-heart"),
    ("herz", "red-heart"),
    ("corazon", "red-heart"),
    ("sheep", "ewe"),
    ("mouton", "ewe"),
    ("bird", "bird"),
    ("oiseau", "bird"),
    ("vogel", "bird"),
    ("pajaro", "bird"),
    ("apple", "red-apple"),
    ("pomme", "red-apple"),
    ("fish", "tropical-fish"),
    ("poisson", "tropical-fish"),
    ("lake", "water-wave"),
    ("truck", "delivery-truck"),
    ("camion", "delivery-truck"),
    ("hill", "mountain"),
    ("colline", "mountain"),
    ("montagne", "mountain"),
    ("berg", "mountain"),
    ("montana", "mountain"),
    ("chien", "dog"),
    ("hund", "dog"),
    ("perro", "dog"),
    ("chat", "cat"),
    ("katze", "cat"),
    ("gato", "cat"),
    ("soleil", "sun"),
    ("sonne", "sun"),
    ("sol", "sun"),
    ("nuage", "cloud"),
    ("wolke", "cloud"),
    ("nube", "cloud"),
    ("maison", "house"),
    ("haus", "house"),
    ("casa", "house"),
];

/// Library pictures matching `query` (a name or keyword in any of the five languages), best first.
pub fn find(query: &str) -> Vec<&'static Art> {
    let q = fold(query);
    if q.is_empty() {
        return Vec::new();
    }
    let lib = library();
    let keyq = q.replace(' ', "-");
    let mut scored: Vec<(u32, &Art)> = Vec::new();
    let alias = ALIASES.iter().find(|(a, _)| singulars(&q).iter().any(|s| s == a)).map(|(_, k)| *k);
    for (i, a) in lib.iter().enumerate() {
        let mut best = 0u32;
        if a.key == keyq || Some(a.key.as_str()) == alias {
            best = 1000;
        }
        for (lang, names) in a.names.iter().enumerate() {
            for (j, n) in names.iter().enumerate() {
                let n = fold(n);
                let s: u32 = if n == q {
                    if j == 0 { 900 } else { 600 }
                } else if singulars(&q).contains(&n) {
                    if j == 0 { 850 } else { 550 }
                } else if j == 0 && n.split(' ').any(|w| singulars(&q).iter().any(|s| s == w)) {
                    400
                } else if n.starts_with(&q) && q.chars().count() >= 3 {
                    200
                } else {
                    0
                };
                // English first, then by language order: a tie goes to the more common reading.
                best = best.max(s.saturating_sub(lang as u32));
            }
        }
        if best > 0 {
            // Earlier pictures in the pack are the more common subjects.
            scored.push((best * 1000 - (i as u32).min(999), a));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, a)| a).collect()
}

/// A few names to try when nothing matched: the closest keys by shared letters.
pub fn suggest(query: &str, n: usize) -> Vec<String> {
    let q = fold(query);
    let grams = |s: &str| -> Vec<String> {
        let c: Vec<char> = s.chars().collect();
        c.windows(2).map(|w| w.iter().collect()).collect()
    };
    let qg = grams(&q);
    let mut scored: Vec<(usize, &str)> = library().iter().map(|a| {
        let kg = grams(&a.key.replace('-', " "));
        (qg.iter().filter(|g| kg.contains(g)).count(), a.key.as_str())
    }).collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().take(n).map(|(_, k)| k.replace('-', " ")).collect()
}

/// Every picture name, grouped by kind, for the model.
pub fn catalogue() -> String {
    let mut out = String::new();
    for (kind, title) in [(Kind::Sky, "sky"), (Kind::Ground, "on the ground"), (Kind::Water, "on water"), (Kind::Item, "objects, food, people")] {
        let names: Vec<String> = library().iter().filter(|a| a.kind == kind).map(|a| a.key.replace('-', " ")).collect();
        out.push_str(&format!("{title}: {}\n", names.join(", ")));
    }
    out
}

/// A colour as (r, g, b) from "#rgb", "#rrggbb" or a common name.
fn parse_colour(s: &str) -> Option<(u8, u8, u8)> {
    crate::ink::parse_color(s).or(match fold(s).as_str() {
        "pink" | "rose" | "rosa" => Some((255, 120, 170)),
        "purple" | "violet" | "lila" | "morado" => Some((150, 70, 200)),
        "brown" | "marron" | "braun" | "cafe" => Some((140, 90, 50)),
        "blau" | "azul" => Some((40, 110, 220)),
        "rot" | "rojo" => Some((220, 40, 40)),
        "grun" | "verde" => Some((50, 170, 60)),
        "gelb" | "amarillo" => Some((255, 210, 0)),
        "schwarz" | "negro" => Some((30, 30, 30)),
        "weiss" | "blanco" => Some((250, 250, 250)),
        "silver" | "argent" => Some((190, 195, 205)),
        _ => None,
    })
}

fn to_hsl((r, g, b): (u8, u8, u8)) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    if (max - min).abs() < 1e-9 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let f = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (f(r), f(g), f(b))
}

fn hex6((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Rewrites every #rrggbb colour of an SVG fragment through `f`.
fn map_colours(body: &str, f: &dyn Fn((u8, u8, u8)) -> (u8, u8, u8)) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(i) = rest.find('#') {
        out.push_str(&rest[..i]);
        let cand = rest.get(i + 1..i + 7).unwrap_or("");
        let after = rest[i + 1..].chars().nth(6);
        if cand.len() == 6 && cand.chars().all(|c| c.is_ascii_hexdigit()) && !after.is_some_and(|c| c.is_ascii_alphanumeric()) {
            let c = crate::ink::parse_color(cand).unwrap_or((0, 0, 0));
            out.push_str(&hex6(f(c)));
            rest = &rest[i + 7..];
        } else {
            out.push('#');
            rest = &rest[i + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// The picture's main colourful hue (by area), if it has one.
fn main_hue(art: &Art) -> Option<f64> {
    let p = picture::render_svg_with(&art.svg(), 64, 64, true).ok()?;
    let mut hist: HashMap<(u8, u8, u8), usize> = HashMap::new();
    for px in p.rgba.chunks(4).filter(|px| px[3] > 200) {
        *hist.entry((px[0], px[1], px[2])).or_default() += 1;
    }
    hist.into_iter().filter(|(c, _)| to_hsl(*c).1 > 0.25 && (0.15..0.9).contains(&to_hsl(*c).2)).max_by_key(|(_, n)| *n).map(|(c, _)| to_hsl(c).0)
}

/// Recolours a picture: colours near its main hue take the hue (and some saturation) of `to`.
fn recolour(art: &Art, body: &str, to: (u8, u8, u8)) -> String {
    let (th, ts, tl) = to_hsl(to);
    let Some(main) = main_hue(art) else { return body.to_string() };
    map_colours(body, &|c| {
        let (h, s, l) = to_hsl(c);
        let dh = ((h - main + 540.0) % 360.0 - 180.0).abs();
        if s < 0.2 || dh > 35.0 {
            return c;
        }
        if ts < 0.12 {
            // Black, white, grey: keep the shading, drop the hue.
            return from_hsl(0.0, 0.0, (l * 0.4 + tl * 0.6).clamp(0.05, 0.97));
        }
        from_hsl(th + (h - main) * 0.3, (s * 0.4 + ts * 0.6).clamp(0.0, 1.0), (l + (tl - 0.5) * 0.5).clamp(0.08, 0.95))
    })
}

/// Richer (factor > 1) or softer (< 1) colours.
fn saturate(body: &str, factor: f64, lighten: f64) -> String {
    map_colours(body, &|c| {
        let (h, s, l) = to_hsl(c);
        if s < 0.08 {
            return c;
        }
        from_hsl(h, (s * factor).min(1.0), (l + lighten).clamp(0.0, 0.97))
    })
}

/// Gives every id in an SVG fragment a prefix (and the references to them), so pictures can share a document.
fn prefix_ids(body: &str, p: &str) -> String {
    if !body.contains("id=") {
        return body.to_string();
    }
    body.replace("id=\"", &format!("id=\"{p}")).replace("url(#", &format!("url(#{p}")).replace("href=\"#", &format!("href=\"#{p}"))
}

/// One placed thing of a scene.
#[derive(Clone, Debug, PartialEq)]
struct Placed {
    art: &'static Art,
    colour: Option<(u8, u8, u8)>,
    /// Bottom-centre anchor in % of the canvas, and height in % of its height; None = automatic.
    at: Option<(f64, f64)>,
    size: Option<f64>,
    flip: bool,
}

/// A scene: what the model wrote, resolved against the library.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Scene {
    sky: Option<String>,
    ground: Option<String>,
    things: Vec<Placed>,
    shapes: Vec<String>,
    /// Own SVGs, with where they go (x %, y %, size %) when given.
    custom: Vec<(Option<Spot>, String)>,
    vivid: i32,
    shiny: bool,
    /// The normalised text, for remembering and editing.
    pub text: String,
    /// What Foxy decided for the model (unknown names, substitutions), to report back.
    pub notes: Vec<String>,
}

/// Skies: colours from the top down.
fn sky_colours(name: &str) -> Option<Vec<&'static str>> {
    Some(match fold(name).as_str() {
        "day" | "sunny" | "blue" | "jour" | "ensoleille" | "tag" | "dia" | "clear" => vec!["#5fb8f0", "#7fc8f5", "#a2d9fa", "#c6e9fc"],
        "sunset" | "coucher de soleil" | "sonnenuntergang" | "atardecer" | "evening" | "soir" => vec!["#4a3b8f", "#a0478f", "#e8665a", "#f9a65a", "#fdd27d"],
        "dawn" | "sunrise" | "morning" | "aube" | "matin" => vec!["#8fb8e8", "#c9c6e6", "#f6c9c0", "#fde3c4"],
        "night" | "nuit" | "nacht" | "noche" => vec!["#0b1638", "#142453", "#1e3570", "#29468a"],
        "cloudy" | "grey" | "gray" | "nuageux" | "overcast" => vec!["#8b9bb0", "#a3b1c2", "#bcc7d4", "#d3dbe4"],
        "storm" | "stormy" | "orage" | "rain" | "rainy" => vec!["#3d4656", "#4f5a6c", "#636f82", "#7a8699"],
        "space" | "espace" | "weltraum" | "espacio" => vec!["#05060f", "#0a0d22", "#111737"],
        "white" | "blanc" | "none" | "paper" | "plain" => vec!["#ffffff"],
        _ => return None,
    })
}

/// Grounds: (back hill colour, ground colour, kind of detail).
/// Words after which a thing's name has ended ("car on the road").
const STOP_WORDS: &[&str] = &[
    "on", "in", "with", "near", "under", "next", "behind", "beside", "by", "over", "above", "flying", "sitting", "standing", "sur", "dans", "avec",
    "pres", "sous", "derriere", "auf", "im", "mit", "neben", "unter", "sobre", "con", "junto", "bajo",
];
/// Words that never name a picture.
const ARTICLES: &[&str] = &["the", "a", "an", "some", "le", "la", "les", "un", "une", "des", "der", "die", "das", "ein", "eine", "el", "los", "las", "una", "unos"];

fn ground_colours(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match fold(name).as_str() {
        "grass" | "garden" | "meadow" | "park" | "herbe" | "jardin" | "gras" | "garten" | "cesped" | "jardin de" | "hills" => ("#8fd16a", "#5db04a", "grass"),
        "field" | "farm" | "champ" | "feld" | "campo" => ("#c8d96a", "#7fbf4d", "field"),
        "sand" | "desert" | "sable" | "arena" | "dunes" => ("#f3d9a0", "#e8c27a", "sand"),
        "beach" | "plage" | "strand" | "playa" => ("#2e8fd6", "#f0d49a", "beach"),
        "snow" | "neige" | "schnee" | "nieve" | "winter" => ("#e8f1fa", "#f8fbff", "snow"),
        "road" | "street" | "route" | "rue" | "strasse" | "carretera" | "calle" => ("#8fd16a", "#5db04a", "road"),
        "city" | "ville" | "stadt" | "ciudad" | "pavement" => ("#b9c0c9", "#9aa3ad", "city"),
        "lake" | "lac" | "see" | "lago" | "pond" | "etang" => ("#8fd16a", "#5db04a", "lake"),
        "sea" | "ocean" | "water" | "mer" | "meer" | "mar" | "eau" | "river" => ("#3d9be0", "#2a7fc4", "sea"),
        "dirt" | "earth" | "soil" | "terre" | "erde" | "tierra" | "mud" => ("#b58a5a", "#94693f", "dirt"),
        "floor" | "table" | "room" | "indoor" | "sol interieur" => ("#e9d6bc", "#d6b98f", "floor"),
        "space" | "moon" | "lunar" => ("#9aa0aa", "#7d838d", "moon"),
        _ => return None,
    })
}

impl Scene {
    /// Parses a scene. `previous` is the scene this canvas showed last, used when the text starts with `edit`.
    pub fn parse(src: &str, previous: Option<&str>) -> Result<Scene> {
        let mut lines: Vec<String> = Vec::new();
        let mut body: Vec<String> = src.split(['\n', ';']).map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with("//")).collect();
        // An inline <svg> may contain ';' or newlines: glue it back together.
        let mut glued: Vec<String> = Vec::new();
        for l in body.drain(..) {
            match glued.last_mut() {
                Some(last) if last.contains("<svg") && !last.contains("</svg>") => {
                    last.push('\n');
                    last.push_str(&l);
                }
                _ => glued.push(l),
            }
        }
        let edit = glued.first().is_some_and(|l| matches!(fold(l).as_str(), "edit" | "same" | "keep" | "modifier" | "garder"));
        if edit {
            glued.remove(0);
            match previous {
                Some(p) => lines.extend(p.lines().map(str::to_string)),
                None => bail!("there is no earlier scene in this canvas to edit: describe the whole scene"),
            }
        }
        for l in glued {
            let f = fold(&l);
            if let Some(what) = f.strip_prefix("remove ").or_else(|| f.strip_prefix("delete ")).or_else(|| f.strip_prefix("enlever ")) {
                let before = lines.len();
                let hits: Vec<&str> = find(what).iter().map(|a| a.key.as_str()).take(3).collect();
                lines.retain(|old| {
                    let first = fold(old).split(' ').find(|w| w.parse::<u32>().is_err()).unwrap_or("").to_string();
                    !(first == what || find(&first).first().is_some_and(|a| hits.contains(&a.key.as_str())))
                });
                if lines.len() == before {
                    bail!("\"remove {what}\": the scene has no {what}");
                }
                continue;
            }
            for prefix in ["sky ", "ground "] {
                if f.starts_with(prefix) {
                    lines.retain(|old| !fold(old).starts_with(prefix));
                }
            }
            lines.push(l);
        }
        let mut scene = Scene { text: lines.join("\n"), ..Scene::default() };
        for l in &lines {
            scene.line(l).map_err(|e| anyhow!("in \"{}\": {e}", foxy_core::clip(l, 60)))?;
        }
        if scene.things.is_empty() && scene.shapes.is_empty() && scene.custom.is_empty() && scene.sky.is_none() && scene.ground.is_none() {
            bail!("the scene is empty: name what to draw, e.g. \"sky day; ground grass; house; tree; sun\"");
        }
        Ok(scene)
    }

    /// What the scene shows, e.g. "a house, 2 trees and the sun on grass under a day sky".
    pub fn summary(&self) -> String {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for t in &self.things {
            let name = t.art.names[0].first().cloned().unwrap_or_else(|| t.art.key.replace('-', " "));
            match counts.iter_mut().find(|(n, _)| *n == name) {
                Some(c) => c.1 += 1,
                None => counts.push((name, 1)),
            }
        }
        let mut parts: Vec<String> = counts.into_iter().map(|(n, c)| if c > 1 { format!("{c} {n}") } else { n }).collect();
        if !self.shapes.is_empty() {
            parts.push(format!("{} shape(s)", self.shapes.len()));
        }
        if !self.custom.is_empty() {
            parts.push("an own SVG".into());
        }
        let mut s = match parts.len() {
            0 => String::new(),
            1 => parts[0].clone(),
            n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
        };
        if let Some(g) = &self.ground {
            s.push_str(&format!(" on {g}"));
        }
        if let Some(k) = &self.sky {
            s.push_str(&format!(" under a {k} sky"));
        }
        s.trim().to_string()
    }

    fn line(&mut self, l: &str) -> Result<()> {
        if let Some(i) = l.find("<svg") {
            let head = fold(&l[..i]);
            let svg = l[i..].to_string();
            let nums: Vec<f64> = head.split_whitespace().filter_map(|w| w.parse().ok()).collect();
            let place = (nums.len() >= 3).then(|| (nums[0], nums[1], nums[2]));
            self.custom.push((place, svg));
            return Ok(());
        }
        let f = fold(l);
        let mut words: Vec<&str> = f.split_whitespace().collect();
        let Some(&first) = words.first() else { return Ok(()) };
        match first {
            "sky" | "ciel" | "himmel" | "cielo" | "background" | "fond" => {
                let rest = words[1..].join(" ");
                if rest.starts_with('#') || rest == "none" || sky_colours(&rest).is_some() {
                    self.sky = Some(rest);
                } else {
                    self.notes.push(format!("sky \"{rest}\" unknown: used day"));
                    self.sky = Some("day".into());
                }
                return Ok(());
            }
            "ground" | "sol" | "boden" | "suelo" | "floor" => {
                let rest = words[1..].join(" ");
                let name = rest.split_whitespace().next().unwrap_or("grass");
                if !(name.starts_with('#') || name == "none" || ground_colours(name).is_some()) {
                    self.notes.push(format!("ground \"{name}\" unknown: used grass"));
                    self.ground = Some("grass".into());
                } else {
                    self.ground = Some(rest);
                }
                return Ok(());
            }
            "vivid" | "colorful" | "colourful" | "vif" | "colore" | "bunt" | "colorido" | "brighter" | "saturate" => {
                self.vivid += 1;
                return Ok(());
            }
            "pastel" | "soft" | "doux" => {
                self.vivid -= 1;
                return Ok(());
            }
            "shiny" | "sparkly" | "brillant" | "glanzend" | "brillante" | "magic" => {
                self.shiny = true;
                self.vivid += 1;
                return Ok(());
            }
            "circle" | "ellipse" | "rect" | "path" => {
                self.shapes.push(l.trim().to_string());
                return Ok(());
            }
            _ => {}
        }
        // Articles go (not "a 20 80", French for "at").
        let numeric = |w: Option<&&str>| w.is_some_and(|w| w.trim_end_matches('%').parse::<f64>().is_ok());
        words = words.iter().enumerate().filter(|&(i, w)| !ARTICLES.contains(w) || numeric(words.get(i + 1))).map(|(_, w)| *w).collect();
        let Some(&first) = words.first() else { return Ok(()) };
        // Scenery said as a thing ("sea", "lake") is the ground, unless the library has that exact picture.
        if words.len() == 1 && find(first).first().is_none_or(|a| a.key != first) {
            let water = matches!(ground_colours(first).map(|g| g.2), Some("sea" | "lake"));
            if water || ground_colours(first).is_some_and(|g| g.2 != "grass") {
                let now = self.ground.as_deref().and_then(|g| g.split_whitespace().next()).and_then(ground_colours).map(|g| g.2);
                let kind = match (ground_colours(first).map(|g| g.2), now) {
                    (Some("sea"), Some("sand" | "beach")) => "beach",
                    (Some("sea" | "lake"), Some("grass" | "field")) => "lake",
                    (Some(k), _) => k,
                    (None, _) => "grass",
                };
                self.ground = Some(kind.to_string());
                return Ok(());
            }
        }
        // [count] name words [colour] [at X Y] [size S] [flip]
        let mut count = 1usize;
        if let Ok(n) = first.parse::<usize>() {
            count = n.clamp(1, 12);
            words.remove(0);
        }
        let mut at = None;
        let mut size = None;
        let mut flip = false;
        let mut colour = None;
        let mut name: Vec<&str> = Vec::new();
        // Where a thing is said in words ("car on the road", "house with a garden") is Foxy's layout: the name
        // ends there.
        let mut ended = false;
        let mut i = 0;
        while i < words.len() {
            let w = words[i];
            let num = |k: usize| words.get(i + k).and_then(|s| s.trim_end_matches('%').parse::<f64>().ok());
            match w {
                "at" | "a" | "en" | "bei" if num(1).is_some() && num(2).is_some() => {
                    at = Some((num(1).unwrap_or(50.0).clamp(-20.0, 120.0), num(2).unwrap_or(80.0).clamp(-20.0, 120.0)));
                    i += 3;
                }
                "size" | "taille" | "grosse" | "tamano" if num(1).is_some() => {
                    size = Some(num(1).unwrap_or(25.0).clamp(1.0, 150.0));
                    i += 2;
                }
                "flip" | "mirror" | "left" | "miroir" => {
                    flip = true;
                    i += 1;
                }
                "x" if num(1).is_some() => {
                    count = (num(1).unwrap_or(1.0) as usize).clamp(1, 12);
                    i += 2;
                }
                _ if w.starts_with('#') || (!name.is_empty() && parse_colour(w).is_some() && find(&format!("{} {w}", name.join(" "))).is_empty()) => {
                    colour = parse_colour(w);
                    i += 1;
                }
                _ if !name.is_empty() && STOP_WORDS.contains(&w) => {
                    ended = true;
                    i += 1;
                }
                _ => {
                    if !ended {
                        name.push(w);
                    }
                    i += 1;
                }
            }
        }
        // A colour word before the name ("red car").
        if colour.is_none() && name.len() >= 2 && parse_colour(name[0]).is_some() && find(&name.join(" ")).is_empty() {
            colour = parse_colour(name[0]);
            name.remove(0);
        }
        let query = name.join(" ");
        let art = find(&query).into_iter().next().ok_or_else(|| anyhow!("no picture called \"{query}\" in Foxy's library; close names: {}", suggest(&query, 6).join(", ")))?;
        for _ in 0..count {
            self.things.push(Placed { art, colour, at, size, flip });
        }
        Ok(())
    }

    /// The scene as one SVG of `w` x `h` pixels.
    pub fn to_svg(&self, w: f64, h: f64) -> String {
        let mut out = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#);
        let has_world = self.sky.is_some() || self.ground.is_some() || self.things.iter().any(|t| matches!(t.art.kind, Kind::Ground | Kind::Sky | Kind::Water));
        let ground_kind = self.ground.as_deref().map(|g| g.split_whitespace().next().unwrap_or("grass").to_string());
        let ground = match (&ground_kind, has_world) {
            (Some(g), _) => Some(g.clone()),
            (None, true) if self.things.iter().any(|t| t.art.kind != Kind::Sky) && self.sky.is_some() => Some("grass".to_string()),
            _ => None,
        };
        let ground = ground.filter(|g| fold(g) != "none");
        // The ground line: share of the height from the top where the ground starts.
        let gh = self.ground.as_deref().and_then(|g| g.split_whitespace().nth(1)).and_then(|n| n.trim_end_matches('%').parse::<f64>().ok()).map(|p| (p / 100.0).clamp(0.05, 0.9));
        let gy = match &ground {
            Some(_) => h * (1.0 - gh.unwrap_or(0.34)),
            None => h,
        };
        // Sky.
        let sky = match (&self.sky, has_world && ground.is_some()) {
            (Some(s), _) => Some(s.clone()),
            (None, true) => Some("day".into()),
            _ => None,
        };
        let mut bg = String::new();
        if let Some(s) = &sky {
            let cols: Vec<String> = if s.starts_with('#') {
                let parts: Vec<&str> = s.split_whitespace().collect();
                let top = parse_colour(parts[0]).unwrap_or((120, 190, 240));
                let bottom = parts.get(1).and_then(|p| parse_colour(p)).unwrap_or(top);
                (0..4).map(|i| {
                    let t = i as f64 / 3.0;
                    let m = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
                    hex6((m(top.0, bottom.0), m(top.1, bottom.1), m(top.2, bottom.2)))
                }).collect()
            } else {
                sky_colours(s).unwrap_or_default().iter().map(|c| c.to_string()).collect()
            };
            let n = cols.len().max(1) as f64;
            for (i, c) in cols.iter().enumerate() {
                let y0 = gy * i as f64 / n;
                bg.push_str(&format!(r#"<rect x="0" y="{y0:.1}" width="{w}" height="{:.1}" fill="{c}"/>"#, gy / n + 1.0));
            }
            let f = fold(s);
            if f == "night" || f == "nuit" || f == "space" || f == "espace" {
                // Stars at fixed pseudo-random places.
                let mut seed = 7u32;
                for _ in 0..28 {
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    let x = (seed >> 8) % 1000;
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    let y = (seed >> 8) % 1000;
                    let r = 1.2 + ((seed >> 4) % 3) as f64 * 0.6;
                    bg.push_str(&format!(r##"<circle cx="{:.1}" cy="{:.1}" r="{:.1}" fill="#fff6d0"/>"##, w * x as f64 / 1000.0, gy * 0.85 * y as f64 / 1000.0, r * h / 500.0));
                }
            }
        }
        // Ground.
        let mut fg = String::new();
        let mut water_y = None;
        if let Some(g) = &ground {
            let (back, front, detail) = if g.starts_with('#') {
                let c = parse_colour(g).unwrap_or((90, 170, 70));
                let (hh, s, l) = to_hsl(c);
                (hex6(from_hsl(hh, s, (l + 0.1).min(0.95))), hex6(c), "custom")
            } else {
                let (b, f, d) = ground_colours(g).unwrap_or(("#8fd16a", "#5db04a", "grass"));
                (b.to_string(), f.to_string(), d)
            };
            let hill = |y: f64, amp: f64, phase: f64| -> String {
                let mut d = format!("M0 {:.1}", y);
                let k = 4;
                for i in 0..k {
                    let x0 = w * i as f64 / k as f64;
                    let x1 = w * (i + 1) as f64 / k as f64;
                    let up = if (i as f64 + phase) as i32 % 2 == 0 { -amp } else { amp * 0.6 };
                    d.push_str(&format!(" Q{:.1} {:.1} {:.1} {:.1}", (x0 + x1) / 2.0, y + up, x1, y));
                }
                format!("{d} L{w} {h} L0 {h} Z")
            };
            match detail {
                "beach" => {
                    // Sea to the horizon, then sand in front.
                    fg.push_str(&format!(r#"<rect x="0" y="{gy:.1}" width="{w}" height="{:.1}" fill="{back}"/>"#, h - gy));
                    fg.push_str(&format!(r##"<rect x="0" y="{gy:.1}" width="{w}" height="{:.1}" fill="#5ab4ec"/>"##, (h - gy) * 0.18));
                    let sy = gy + (h - gy) * 0.45;
                    fg.push_str(&format!(r#"<path d="{}" fill="{front}"/>"#, hill(sy, h * 0.03, 0.5)));
                    water_y = Some(gy + (h - gy) * 0.3);
                }
                "sea" => {
                    fg.push_str(&format!(r#"<rect x="0" y="{gy:.1}" width="{w}" height="{:.1}" fill="{front}"/>"#, h - gy));
                    fg.push_str(&format!(r#"<rect x="0" y="{gy:.1}" width="{w}" height="{:.1}" fill="{back}"/>"#, (h - gy) * 0.3));
                    for i in 0..5 {
                        let y = gy + (h - gy) * (0.42 + i as f64 * 0.12);
                        let x = w * (0.1 + (i * 37 % 70) as f64 / 100.0);
                        fg.push_str(&format!(r##"<path d="M{:.1} {y:.1} q{:.1} {:.1} {:.1} 0" stroke="#7cc4f2" stroke-width="{:.1}" fill="none"/>"##, x, w * 0.03, -h * 0.015, w * 0.06, h * 0.006));
                    }
                    water_y = Some(gy + (h - gy) * 0.35);
                }
                _ => {
                    fg.push_str(&format!(r#"<path d="{}" fill="{back}"/>"#, hill(gy - h * 0.02, h * 0.07, 0.0)));
                    fg.push_str(&format!(r#"<path d="{}" fill="{front}"/>"#, hill(gy + h * 0.03, h * 0.025, 1.0)));
                }
            }
            match detail {
                "road" => {
                    let (ry, rh) = (gy + (h - gy) * 0.48, (h - gy) * 0.3);
                    fg.push_str(&format!(r##"<rect x="0" y="{ry:.1}" width="{w}" height="{rh:.1}" fill="#5b6170"/>"##));
                    fg.push_str(&format!(r##"<rect x="0" y="{:.1}" width="{w}" height="{:.1}" fill="#4a4f5c"/>"##, ry + rh * 0.86, rh * 0.14));
                    let n = 7;
                    for i in 0..n {
                        let x = w * (i as f64 + 0.25) / n as f64;
                        fg.push_str(&format!(r##"<rect x="{x:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="#f2f2f2"/>"##, ry + rh * 0.45, w / n as f64 * 0.5, rh * 0.09));
                    }
                    water_y = None;
                }
                "lake" => {
                    let (cx, cy, rx, ry) = (w * 0.5, gy + (h - gy) * 0.55, w * 0.3, (h - gy) * 0.26);
                    fg.push_str(&format!(r##"<ellipse cx="{cx:.1}" cy="{cy:.1}" rx="{:.1}" ry="{:.1}" fill="#3d8fd6"/>"##, rx * 1.04, ry * 1.12));
                    fg.push_str(&format!(r##"<ellipse cx="{cx:.1}" cy="{cy:.1}" rx="{rx:.1}" ry="{ry:.1}" fill="#5aaee8"/>"##));
                    for (dx, dy, l) in [(-0.4, -0.3, 0.25), (0.15, 0.1, 0.3), (-0.1, 0.45, 0.2)] {
                        fg.push_str(&format!(r##"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="{:.1}" fill="#a9dcf7"/>"##, cx + rx * dx, cy + ry * dy, rx * l, ry * 0.08, ry * 0.04));
                    }
                    water_y = Some(cy + ry * 0.2);
                }
                "field" => {
                    for i in 0..4 {
                        let y = gy + (h - gy) * (0.3 + i as f64 * 0.17);
                        fg.push_str(&format!(r##"<rect x="0" y="{y:.1}" width="{w}" height="{:.1}" fill="#9ccc55"/>"##, (h - gy) * 0.06));
                    }
                }
                "grass" => {
                    // Little tufts.
                    for i in 0..9 {
                        let x = w * (0.05 + i as f64 * 0.11);
                        let y = gy + (h - gy) * (0.35 + ((i * 47) % 50) as f64 / 100.0);
                        let s = h * 0.018;
                        fg.push_str(&format!(r##"<path d="M{x:.1} {y:.1} l{:.1} {:.1} l{:.1} {:.1} l{:.1} {:.1} l{:.1} {:.1} z" fill="#4c9a3c"/>"##, s * 0.4, -s * 1.6, s * 0.4, s * 1.2, s * 0.5, -s * 1.5, s * 0.3, s * 1.9));
                    }
                }
                _ => {}
            }
        }
        // Things: automatic places for those without one.
        let mut placed: Vec<(f64, String)> = Vec::new(); // (depth = base y, svg)
        let mut sky_layer: Vec<String> = Vec::new();
        let world = ground.is_some() || sky.is_some();
        let autos: Vec<usize> = (0..self.things.len()).filter(|&i| self.things[i].at.is_none()).collect();
        let kind_of = |t: &Placed| -> Kind {
            match t.art.kind {
                Kind::Water if water_y.is_none() => Kind::Ground,
                Kind::Item => Kind::Ground,
                k => k,
            }
        };
        let height_of = |t: &Placed| -> f64 {
            let base = t.size.unwrap_or(t.art.size);
            let alone = self.things.len() == 1 && !world;
            h * (if alone && t.size.is_none() { (base * 2.2).clamp(40.0, 72.0) } else { base }) / 100.0
        };
        let mut positions: Vec<(f64, f64, f64)> = vec![(0.0, 0.0, 0.0); self.things.len()]; // x, base y, height
        for (i, t) in self.things.iter().enumerate() {
            if let Some((x, y)) = t.at {
                positions[i] = (w * x / 100.0, h * y / 100.0, height_of(t));
            }
        }
        // Water things on the water line, spread.
        let water_autos: Vec<usize> = autos.iter().copied().filter(|&i| kind_of(&self.things[i]) == Kind::Water).collect();
        for (n, &i) in water_autos.iter().enumerate() {
            let t = &self.things[i];
            let x = w * (n as f64 + 1.0) / (water_autos.len() as f64 + 1.0);
            positions[i] = (x, water_y.unwrap_or(gy) + h * 0.02, height_of(t));
        }
        // Ground things: big ones in a back row on the ground line, smaller ones in a front row; each row spread
        // evenly, shrunk to fit the width.
        let ground_autos: Vec<usize> = autos.iter().copied().filter(|&i| matches!(kind_of(&self.things[i]), Kind::Ground)).collect();
        let (mut back, mut front): (Vec<usize>, Vec<usize>) = ground_autos.iter().partition(|&&i| height_of(&self.things[i]) >= h * 0.33 || ground.is_none());
        if back.is_empty() && front.len() > 3 {
            back = front.split_off(front.len() / 2);
            std::mem::swap(&mut back, &mut front);
        }
        let floor = if ground.is_some() { gy } else { h * 0.5 };
        for (row, base) in [(&back, if ground.is_some() { gy + h * 0.03 } else { h * 0.5 }), (&front, (floor + (h - floor) * 0.6).min(h * 0.96))] {
            if row.is_empty() {
                continue;
            }
            let widths: Vec<f64> = row.iter().map(|&i| height_of(&self.things[i]) * self.things[i].art.aspect()).collect();
            let total: f64 = widths.iter().sum::<f64>() * 1.15;
            let shrink = if total > w * 0.94 { w * 0.94 / total } else { 1.0 };
            let gap = (w - total * shrink) / (row.len() as f64 + 1.0);
            let mut x = gap;
            for (k, &i) in row.iter().enumerate() {
                let wi = widths[k] * 1.15 * shrink;
                let ht = height_of(&self.things[i]) * shrink;
                // Without a world, a lone row sits centred on the canvas.
                let base_y = if ground.is_none() && sky.is_none() { (h + ht) / 2.0 } else { base };
                positions[i] = (x + wi / 2.0, base_y, ht);
                x += wi + gap;
            }
        }
        // Sky things: in the upper band, the sun or moon first; each takes the free slot farthest from what
        // already stands there (tall trees, mountains, other clouds).
        let sky_autos: Vec<usize> = autos.iter().copied().filter(|&i| kind_of(&self.things[i]) == Kind::Sky).collect();
        let big_light = |t: &Placed| matches!(t.art.key.as_str(), "sun" | "sun-with-face" | "crescent-moon" | "full-moon" | "full-moon-face" | "sun-behind-cloud" | "sun-behind-small-cloud" | "ringed-planet");
        let mut order: Vec<usize> = sky_autos.clone();
        order.sort_by_key(|&i| !big_light(&self.things[i]));
        let mut taken: Vec<(f64, f64, f64, f64)> = (0..self.things.len())
            .filter(|&i| positions[i].2 > 0.0)
            .map(|i| {
                let (x, base, ht) = positions[i];
                let hw = ht * self.things[i].art.aspect() / 2.0;
                (x - hw, base - ht, x + hw, base)
            })
            .collect();
        for (n, i) in order.into_iter().enumerate() {
            let t = &self.things[i];
            let ht = height_of(t).min(gy * 0.45);
            let hw = ht * t.art.aspect() / 2.0;
            let prefer = if big_light(t) { [0.82, 0.18, 0.66, 0.34, 0.5] } else { [0.2, 0.5, 0.35, 0.65, 0.08] };
            let mut best = (f64::MAX, w * 0.5, h * 0.05);
            for (k, fx) in prefer.iter().chain([0.92, 0.28, 0.58, 0.75, 0.42].iter()).enumerate() {
                for top in [0.04, 0.1, 0.16] {
                    let (x, y0) = (fx * w, h * top);
                    let r = (x - hw, y0, x + hw, y0 + ht);
                    let overlap: f64 = taken.iter().map(|o| ((r.2.min(o.2) - r.0.max(o.0)).max(0.0)) * ((r.3.min(o.3) - r.1.max(o.1)).max(0.0))).sum();
                    let cost = overlap + k as f64 * h * 0.5 + top * h * 2.0 + if r.0 < 0.0 || r.2 > w { w * h } else { 0.0 };
                    if cost < best.0 {
                        best = (cost, x, y0);
                    }
                }
            }
            let _ = n;
            positions[i] = (best.1, best.2 + ht, ht);
            taken.push((best.1 - hw, best.2, best.1 + hw, best.2 + ht));
        }
        for (i, t) in self.things.iter().enumerate() {
            let (x, base, ht) = positions[i];
            let svg = self.place(t, i, x, base, ht);
            if kind_of(t) == Kind::Sky && t.at.is_none() {
                sky_layer.push(svg);
            } else {
                placed.push((base, svg));
            }
            if self.shiny
                && kind_of(t) != Kind::Sky
                && let Some(sp) = find("sparkles").first()
            {
                let s = Placed { art: sp, colour: None, at: None, size: None, flip: false };
                let sh = ht * 0.28;
                placed.push((base + 1.0, self.place(&s, 900 + i, x + ht * 0.35, base - ht * 0.6, sh)));
            }
        }
        placed.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.push_str(&bg);
        for s in &sky_layer {
            out.push_str(s);
        }
        out.push_str(&fg);
        for (_, s) in &placed {
            out.push_str(s);
        }
        for s in &self.shapes {
            out.push_str(&shape_svg(s, w, h));
        }
        for (k, (place, svg)) in self.custom.iter().enumerate() {
            out.push_str(&custom_svg(svg, *place, w, h, k));
        }
        out.push_str("</svg>");
        if self.vivid != 0 {
            let f = if self.vivid > 0 { 1.0 + 0.3 * self.vivid as f64 } else { 0.65 };
            let l = if self.vivid > 0 { 0.0 } else { 0.08 };
            return saturate(&out, f, l);
        }
        out
    }

    /// One picture at (x, base) bottom-centre, `ht` pixels tall.
    fn place(&self, t: &Placed, i: usize, x: f64, base: f64, ht: f64) -> String {
        let (x0, y0, x1, y1) = t.art.content();
        let s = ht / (y1 - y0).max(1e-6);
        let cx = (x0 + x1) / 2.0;
        let body = match t.colour {
            Some(c) => recolour(t.art, &t.art.body, c),
            None => t.art.body.clone(),
        };
        let body = prefix_ids(&body, &format!("a{i}-"));
        let (sx, tx) = if t.flip { (-s, x + cx * s) } else { (s, x - cx * s) };
        format!(r#"<g transform="translate({tx:.2} {:.2}) scale({sx:.4} {s:.4})">{body}</g>"#, base - y1 * s)
    }
}

/// An own shape in % of the canvas: "circle x y r #fill", "ellipse x y rx ry #fill", "rect x y w h #fill",
/// "path <d> #fill" (radius in % of the height).
fn shape_svg(line: &str, w: f64, h: f64) -> String {
    let words: Vec<&str> = line.split_whitespace().collect();
    let colour = words.iter().rev().find_map(|w| parse_colour(w)).map(hex6).unwrap_or_else(|| "#333333".into());
    let nums: Vec<f64> = words.iter().skip(1).filter_map(|w| w.parse::<f64>().ok()).collect();
    let (px, py) = (w / 100.0, h / 100.0);
    match words.first().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("circle") if nums.len() >= 3 => format!(r#"<circle cx="{:.1}" cy="{:.1}" r="{:.1}" fill="{colour}"/>"#, nums[0] * px, nums[1] * py, nums[2] * py),
        Some("ellipse") if nums.len() >= 4 => format!(r#"<ellipse cx="{:.1}" cy="{:.1}" rx="{:.1}" ry="{:.1}" fill="{colour}"/>"#, nums[0] * px, nums[1] * py, nums[2] * px, nums[3] * py),
        Some("rect") if nums.len() >= 4 => format!(r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{colour}"/>"#, nums[0] * px, nums[1] * py, nums[2] * px, nums[3] * py),
        Some("path") => {
            let d: Vec<&str> = words[1..].iter().copied().filter(|w| parse_colour(w).is_none() || w.parse::<f64>().is_ok()).collect();
            format!(r#"<path transform="scale({px:.4} {py:.4})" d="{}" fill="{colour}"/>"#, d.join(" "))
        }
        _ => String::new(),
    }
}

/// An own SVG: over the whole canvas (fitted, centred), or at (x, base) % with a height in %.
fn custom_svg(svg: &str, place: Option<Spot>, w: f64, h: f64, k: usize) -> String {
    let Some(open_end) = svg.find('>') else { return String::new() };
    let Some(close) = svg.rfind("</svg>") else { return String::new() };
    let open = &svg[..open_end];
    let body = prefix_ids(&svg[open_end + 1..close], &format!("c{k}-"));
    let attr = |name: &str| -> Option<String> {
        let i = open.find(&format!("{name}=\""))? + name.len() + 2;
        Some(open[i..].split('"').next()?.to_string())
    };
    let (vx, vy, vw, vh) = match attr("viewBox") {
        Some(vb) => {
            let n: Vec<f64> = vb.split([' ', ',']).filter_map(|s| s.parse().ok()).collect();
            if n.len() == 4 { (n[0], n[1], n[2], n[3]) } else { (0.0, 0.0, w, h) }
        }
        None => (0.0, 0.0, attr("width").and_then(|s| s.trim_end_matches("px").parse().ok()).unwrap_or(w), attr("height").and_then(|s| s.trim_end_matches("px").parse().ok()).unwrap_or(h)),
    };
    let (s, tx, ty) = match place {
        Some((x, y, size)) => {
            let s = h * size / 100.0 / vh.max(1e-6);
            (s, w * x / 100.0 - (vx + vw / 2.0) * s, h * y / 100.0 - (vy + vh) * s)
        }
        None => {
            let s = (w / vw.max(1e-6)).min(h / vh.max(1e-6));
            (s, (w - vw * s) / 2.0 - vx * s, (h - vh * s) / 2.0 - vy * s)
        }
    };
    format!(r#"<g transform="translate({tx:.2} {ty:.2}) scale({s:.4})">{body}</g>"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_unpacks_with_names_in_five_languages() {
        let lib = library();
        assert!(lib.len() >= 300, "{} pictures", lib.len());
        let house = lib.iter().find(|a| a.key == "house").unwrap();
        assert_eq!(house.kind, Kind::Ground);
        assert!(house.names[1].iter().any(|n| n == "maison"));
        assert!(house.names[4].iter().any(|n| n == "منزل"));
        assert!(picture::render_svg(&house.svg(), 64, 64).is_ok());
    }

    #[test]
    fn lookup_is_multilingual_and_forgiving() {
        for (q, key) in [
            ("house", "house"),
            ("maison", "house"),
            ("Haus", "house"),
            ("casa", "house"),
            ("منزل", "house"),
            ("cat", "cat"),
            ("chat", "cat"),
            ("Katze", "cat"),
            ("car", "automobile"),
            ("voiture", "automobile"),
            ("trees", "deciduous-tree"),
            ("arbre", "deciduous-tree"),
            ("gâteau d’anniversaire", "birthday-cake"),
            ("birthday cake", "birthday-cake"),
            ("sun", "sun"),
            ("soleil", "sun"),
            ("dog", "dog"),
            ("perro", "dog"),
            ("mountain", "mountain"),
            ("sailboat", "sailboat"),
        ] {
            let hit = find(q).first().map(|a| a.key.clone());
            assert_eq!(hit.as_deref(), Some(key), "{q}");
        }
        assert!(find("zzzz").is_empty());
        assert!(!suggest("hous", 3).is_empty());
        assert!(catalogue().contains("house"));
    }

    #[test]
    fn scenes_lay_out_and_render() {
        let s = Scene::parse("sky day; ground grass; house; tree; sun; 2 clouds; cat", None).unwrap();
        assert_eq!(s.things.len(), 6);
        let svg = s.to_svg(1000.0, 600.0);
        let p = picture::render_svg_with(&svg, 0, 0, true).unwrap();
        assert_eq!((p.w, p.h), (1000, 600));
        // The top is sky blue and the bottom grass green.
        let at = |x: u32, y: u32| &p.rgba[((y * p.w + x) * 4) as usize..((y * p.w + x) * 4 + 3) as usize];
        assert!(at(20, 5)[2] > 200, "sky at the top: {:?}", at(20, 5));
        assert!(at(20, 595)[1] > at(20, 595)[0], "grass at the bottom: {:?}", at(20, 595));
    }

    #[test]
    fn colours_positions_and_edits() {
        let red = Scene::parse("red car", None).unwrap();
        assert!(red.things[0].colour.is_some() && red.things[0].art.key == "automobile");
        let blue = Scene::parse("car blue at 30 80 size 20 flip", None).unwrap();
        assert_eq!(blue.things[0].at, Some((30.0, 80.0)));
        assert_eq!(blue.things[0].size, Some(20.0));
        assert!(blue.things[0].flip);
        let svg = blue.to_svg(800.0, 500.0);
        assert!(picture::render_svg(&svg, 0, 0).is_ok());
        // Edits build on the last scene: a tree added, the sky replaced, the car removed.
        let base = Scene::parse("sky day; ground road; car; sun", None).unwrap();
        let e = Scene::parse("edit; tree; sky sunset; remove car", Some(&base.text)).unwrap();
        assert!(e.text.contains("sky sunset") && !e.text.contains("sky day") && !e.text.contains("car"));
        assert_eq!(e.things.len(), 2);
        assert!(Scene::parse("edit; tree", None).is_err());
        let err = Scene::parse("ground grass; flibbertigibbet", None).unwrap_err().to_string();
        assert!(err.contains("no picture called"), "{err}");
    }

    #[test]
    fn small_models_phrasing_is_understood() {
        // How haiku wrote scenes in the measured runs.
        let s = Scene::parse("sky sunset; ground road; red car on the road; house with garden; a tree on the left at 20 80", None).unwrap();
        let keys: Vec<&str> = s.things.iter().map(|t| t.art.key.as_str()).collect();
        assert_eq!(keys, ["automobile", "house", "deciduous-tree"]);
        assert!(s.things[0].colour.is_some());
        assert_eq!(s.things[2].at, Some((20.0, 80.0)));
        assert!(s.notes.is_empty(), "{:?}", s.notes);
        // "sea" is scenery, not a seal; "ground none" means no ground.
        let beach = Scene::parse("sky day; ground sand; sea; 2 palm trees", None).unwrap();
        assert_eq!(beach.ground.as_deref(), Some("beach"));
        assert!(beach.things.iter().all(|t| t.art.key == "palm-tree"));
        let cake = Scene::parse("sky day; ground none; birthday cake", None).unwrap();
        assert!(cake.notes.is_empty(), "{:?}", cake.notes);
        assert!(!cake.to_svg(400.0, 300.0).contains("#5db04a"), "no grass");
    }

    #[test]
    fn recolouring_moves_the_main_hue() {
        let car = find("car")[0];
        let body = recolour(car, &car.body, (30, 90, 230));
        assert_ne!(body, car.body);
        let a = Art { body, ..car.clone() };
        let hue = main_hue(&a).unwrap();
        assert!((hue - 222.0).abs() < 30.0, "blue now: {hue}");
        assert!(saturate("<path fill=\"#808080\"/><path fill=\"#cc6666\"/>", 1.5, 0.0).contains("#808080"));
    }

    #[test]
    fn own_shapes_and_svgs_take_canvas_percent() {
        assert!(shape_svg("circle 50 50 10 #ff0000", 1000.0, 500.0).contains(r#"cx="500.0" cy="250.0" r="50.0""#));
        let s = custom_svg(r#"<svg viewBox="0 0 10 10"><rect id="a" width="10" height="10" fill="url(#a)"/></svg>"#, None, 200.0, 100.0, 0);
        assert!(s.contains("scale(10.0000)") && s.contains("url(#c0-a)"), "{s}");
        let sc = Scene::parse("svg at 50 90 size 40 <svg viewBox=\"0 0 10 10\"><circle cx=\"5\" cy=\"5\" r=\"5\" fill=\"#f00\"/></svg>", None).unwrap();
        assert_eq!(sc.custom.len(), 1);
    }
}
