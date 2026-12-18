//! Foxy's hands beyond click / type / keys / scroll: drag, draw (Foxy Ink), Guide-mode marks, hover, the clipboard,
//! window placement. Also the single rule for when Foxy's own pointer shows ([`shows_pointer`]).
//!
//! Points can be given three ways (`coords`): screen pixels (default), image pixels of the latest screenshot, or a
//! 0..1000 grid over the window Foxy works in. An integer instead of a point is an element id.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_core::ghost::ink::Mark;
use foxy_core::{Element, Pose, Rect, clip};
use foxy_hands::ink::{self, Drawing, Fit, Op, Pen, Pt, Speed};
use foxy_hands::pen;
use foxy_hands::stroke::{self, DragStyle};
use foxy_hands::{Button, Modifier};
use serde_json::Value;

use super::shared::Route;
use super::{Run, label};

mod paint;

/// The kinds of action, for the pointer rule. The full list is the rule's table (its test checks every kind);
/// only the mouse kinds are passed by the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum Gesture {
    Click,
    /// Typing that first clicks into the field with the real mouse.
    TypeClickingField,
    Type,
    Keys,
    HoldKeys,
    Scroll,
    Drag,
    Draw,
    DrawOnOverlay,
    PastePicture,
    Hover,
    SetValue,
    Launch,
    Focus,
    Window,
    Clipboard,
    Guide,
    Wait,
}

/// Foxy's own pointer shows only while the real mouse is used: a click, drag, stroke, hover or wheel turn at a point
/// done with borrowed input. UI Automation, posted messages, the keyboard and Foxy's overlay never show it.
pub(super) fn shows_pointer(g: Gesture, route: Route) -> bool {
    use Gesture::*;
    route == Route::Borrow && matches!(g, Click | TypeClickingField | Scroll | Drag | Draw | Hover)
}

/// How points are given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coords {
    Screen,
    /// Pixels of the latest screenshot.
    Image,
    /// 0..1000 on both axes over the window Foxy works in.
    Grid,
}

impl Coords {
    pub(super) fn parse(v: &Value) -> Result<Coords> {
        match v.as_str().map(|s| s.trim().to_ascii_lowercase()) {
            None => Ok(Coords::Screen),
            Some(s) if s.is_empty() || s == "screen" => Ok(Coords::Screen),
            Some(s) if s == "image" => Ok(Coords::Image),
            Some(s) if s == "grid" => Ok(Coords::Grid),
            Some(s) => bail!("coords \"{s}\": use screen, image or grid"),
        }
    }
}

/// A grid point (0..1000) in the window `r`.
pub(super) fn grid_point(r: Rect, gx: f64, gy: f64) -> (i32, i32) {
    let f = |g: f64, o: i32, span: i32| o + (g.clamp(0.0, 1000.0) / 1000.0 * span.max(1) as f64).round() as i32;
    (f(gx, r.x, r.w), f(gy, r.y, r.h))
}

/// The button of a `button` argument.
pub(super) fn button_arg(v: &Value) -> Button {
    match v.as_str() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    }
}

/// One Guide-mode command (Freefall's grammar and more): marks Foxy draws on his overlay to show the user where
/// things are, without clicking anything.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum GuideCmd {
    Point(Spot, String),
    Circle(Spot, Option<f64>, String),
    Arrow(Option<Spot>, Spot, String),
    Highlight(Area, String),
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Spot {
    At(f64, f64),
    Id(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Area {
    Rect(f64, f64, f64, f64),
    Id(u32),
}

/// Parses Guide commands, one per line or separated by `;`:
/// `point X Y ["label"]`, `point #N ["label"]`, `circle X Y [R] ["label"]`, `circle #N`, `arrow X1 Y1 X2 Y2
/// ["label"]`, `arrow #N ["label"]` (pointing at the element), `highlight X Y W H ["label"]`, `highlight #N`,
/// `clear`.
pub(super) fn parse_guide(src: &str) -> Result<Vec<GuideCmd>> {
    let mut out = Vec::new();
    for line in src.split(['\n', ';']).map(str::trim).filter(|l| !l.is_empty()) {
        let (head, label) = match (line.find('"'), line.rfind('"')) {
            (Some(a), Some(b)) if b > a => (line[..a].trim(), line[a + 1..b].to_string()),
            _ => (line, String::new()),
        };
        let mut words = head.split_whitespace();
        let verb = words.next().unwrap_or("").to_ascii_lowercase();
        let args: Vec<&str> = words.collect();
        let id = |s: &str| s.strip_prefix('#').and_then(|n| n.parse::<u32>().ok());
        let nums = || -> Result<Vec<f64>> {
            args.iter().map(|a| a.trim_end_matches(',').parse::<f64>().map_err(|_| anyhow!("\"{a}\" is not a number"))).collect()
        };
        let bad = || anyhow!("can't read \"{}\": see the guide tool's commands", clip(line, 60));
        let cmd = match (verb.as_str(), args.as_slice()) {
            ("clear", []) => GuideCmd::Clear,
            ("point" | "pointer" | "show", [n]) => GuideCmd::Point(Spot::Id(id(n).ok_or_else(bad)?), label),
            ("point" | "pointer" | "show", [_, _]) => {
                let v = nums()?;
                GuideCmd::Point(Spot::At(v[0], v[1]), label)
            }
            ("circle", [n]) => GuideCmd::Circle(Spot::Id(id(n).ok_or_else(bad)?), None, label),
            ("circle", [_, _]) | ("circle", [_, _, _]) => {
                let v = nums()?;
                GuideCmd::Circle(Spot::At(v[0], v[1]), v.get(2).copied(), label)
            }
            ("arrow", [n]) => GuideCmd::Arrow(None, Spot::Id(id(n).ok_or_else(bad)?), label),
            ("arrow", [_, _, _, _]) => {
                let v = nums()?;
                GuideCmd::Arrow(Some(Spot::At(v[0], v[1])), Spot::At(v[2], v[3]), label)
            }
            ("highlight" | "box", [n]) => GuideCmd::Highlight(Area::Id(id(n).ok_or_else(bad)?), label),
            ("highlight" | "box", [_, _, _, _]) => {
                let v = nums()?;
                GuideCmd::Highlight(Area::Rect(v[0], v[1], v[2], v[3]), label)
            }
            _ => return Err(bad()),
        };
        out.push(cmd);
    }
    if out.is_empty() {
        bail!("no guide commands given");
    }
    Ok(out)
}

/// Which way a canvas app names its tools and colours: candidate names (English, French) per pen tool word.
fn tool_names(tool: &str) -> &'static [&'static str] {
    match tool.trim().to_lowercase().as_str() {
        "pencil" | "crayon" => &["pencil", "crayon"],
        "brush" | "brushes" | "pinceau" | "pinceaux" | "marker" | "feutre" => &["brushes", "brush", "pinceaux", "pinceau"],
        "pen" | "stylo" => &["pen", "stylo", "ballpoint pen", "stylo à bille", "brushes", "pinceaux"],
        "highlighter" | "surligneur" => &["highlighter", "surligneur"],
        "fill" | "bucket" | "remplissage" => &["fill", "fill with color", "remplissage"],
        "eraser" | "gomme" => &["eraser", "gomme"],
        _ => &[],
    }
}

/// Roles of the controls that pick a tool or a colour.
const PICKER_ROLES: &[&str] = &["button", "radio", "listitem", "menuitem", "tabitem", "checkbox", "splitbutton"];
/// Names of a stroke-size slider.
const SIZE_NAMES: &[&str] = &["size", "taille", "stroke width", "épaisseur", "thickness", "width"];
/// Names that mark a drawing surface in the element table.
const CANVAS_WORDS: &[&str] = &["canvas", "zone de dessin", "drawing area", "dessin", "whiteboard", "tableau blanc", "sketch"];

/// The element that picks `tool`, if the screen has one.
pub(super) fn find_tool<'a>(scene: &'a [Element], tool: &str) -> Option<&'a Element> {
    let names = tool_names(tool);
    let pickers = || scene.iter().filter(|e| PICKER_ROLES.contains(&e.role.as_str()) && e.enabled);
    names.iter().find_map(|n| pickers().find(|e| e.name.trim().eq_ignore_ascii_case(n) || e.name.trim().to_lowercase() == *n))
}

/// The palette entry closest to `rgb` (within a clear margin), from controls named after colours.
pub(super) fn find_colour(scene: &[Element], rgb: (u8, u8, u8)) -> Option<(&Element, f64)> {
    let d = |a: (u8, u8, u8)| {
        let f = |x: u8, y: u8| (x as f64 - y as f64).powi(2);
        (f(a.0, rgb.0) + f(a.1, rgb.1) + f(a.2, rgb.2)).sqrt()
    };
    scene
        .iter()
        .filter(|e| PICKER_ROLES.contains(&e.role.as_str()) && e.enabled)
        .filter_map(|e| ink::parse_color(&e.name).map(|c| (e, d(c))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .filter(|(_, dist)| *dist <= 110.0)
}

/// The canvas: an element whose name says it is a drawing surface, else None.
pub(super) fn canvas_element(scene: &[Element]) -> Option<&Element> {
    scene
        .iter()
        .filter(|e| !e.hidden && e.rect.w >= 100 && e.rect.h >= 100)
        .filter(|e| e.role == "canvas" || CANVAS_WORDS.iter().any(|w| e.name.to_lowercase().contains(w)))
        .max_by_key(|e| e.rect.w as i64 * e.rect.h as i64)
}

/// How sure the drawing check is, in words.
pub(super) fn describe_score(s: ink::Score, fills: usize) -> String {
    let nums = format!("recall {:.2}, precision {:.2}, IoU {:.2}", s.recall, s.precision, s.iou);
    if fills > 0 {
        // Fills change whole areas: only the strokes' recall is meaningful.
        return if s.recall >= 0.85 {
            format!("verified: the canvas shows the strokes (recall {:.2}; fills not scored)", s.recall)
        } else {
            format!("unverified: only {:.0}% of the strokes show on the canvas ({nums})", s.recall * 100.0)
        };
    }
    if s.verified() {
        format!("verified: the canvas matches the drawing ({nums})")
    } else if s.recall < 0.3 {
        format!("unverified: almost nothing appeared on the canvas ({nums}); is a drawing tool selected and the canvas visible?")
    } else {
        format!("unverified: the canvas only partly matches ({nums})")
    }
}

/// The state of a drawing played across borrows of the real mouse (a borrow the user interrupts resumes at the
/// next stroke instead of starting over).
#[derive(Default)]
struct Playback {
    canvas: Option<Rect>,
    ops: Vec<Op>,
    next: usize,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    /// The pen tool in use before a fill switched to the bucket.
    tool: Option<String>,
    notes: Vec<String>,
    /// Strokes Foxy's own pen drew, and whether the app moved the real cursor along (it was put back).
    pen: usize,
    promoted: bool,
}

impl Run<'_> {
    /// The window Foxy works in, as a screen rectangle.
    fn work_rect(&self) -> Rect {
        if self.scene.window_rect.is_empty() { foxy_eyes::virtual_screen() } else { self.scene.window_rect }
    }

    /// A point from an argument: an element id (its centre) or [x, y] in `coords`.
    pub(super) fn point_of(&self, v: &Value, coords: Coords) -> Result<((i32, i32), Option<Element>)> {
        if let Some(id) = v.as_u64() {
            let e = self.scene.element(id as u32).cloned().ok_or_else(|| anyhow!("there is no element #{id} on the current screen"))?;
            if e.hidden || e.rect.is_empty() {
                bail!("element #{id} has no area on screen");
            }
            return Ok((e.rect.center(), Some(e)));
        }
        let pair = v.as_array().filter(|a| a.len() == 2).and_then(|a| Some((a[0].as_f64()?, a[1].as_f64()?)));
        let (x, y) = pair.ok_or_else(|| anyhow!("a point is an element id or [x, y], got {v}"))?;
        Ok((self.convert(x, y, coords)?, None))
    }

    /// A point given in `coords` on the screen.
    pub(super) fn convert(&self, x: f64, y: f64, coords: Coords) -> Result<(i32, i32)> {
        Ok(match coords {
            Coords::Screen => (x.round() as i32, y.round() as i32),
            Coords::Image => self.shot.ok_or_else(|| anyhow!("there is no screenshot for image coords; call see_screen first"))?.to_screen(x as i64, y as i64),
            Coords::Grid => grid_point(self.work_rect(), x, y),
        })
    }

    /// A length given in `coords`, in screen pixels.
    fn length(&self, d: f64, coords: Coords) -> i32 {
        let scale = match coords {
            Coords::Screen => 1.0,
            Coords::Grid => self.work_rect().w as f64 / 1000.0,
            Coords::Image => self.shot.map_or(1.0, |s| s.rect.w as f64 / s.w.max(1) as f64),
        };
        (d * scale).round() as i32
    }

    /// A rectangle given as [x, y, w, h] in `coords`, or an element id.
    fn rect_of(&self, v: &Value, coords: Coords) -> Result<Rect> {
        if let Some(id) = v.as_u64() {
            let e = self.scene.element(id as u32).ok_or_else(|| anyhow!("there is no element #{id} on the current screen"))?;
            return Ok(e.rect);
        }
        let n: Vec<f64> = v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
        if n.len() != 4 {
            bail!("an area is an element id or [x, y, w, h], got {v}");
        }
        let (x0, y0) = self.convert(n[0], n[1], coords)?;
        let (x1, y1) = self.convert(n[0] + n[2], n[1] + n[3], coords)?;
        Ok(Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs().max(1), (y1 - y0).abs().max(1)))
    }

    /// The tools of this module; None for other names.
    pub(super) fn act_tool(&mut self, name: &str, a: &Value) -> Option<Result<String>> {
        Some(match name {
            "drag" => self.tool_drag(a),
            "draw" => self.tool_draw(a),
            "guide" => self.tool_guide(a),
            "hover" => self.tool_hover(a),
            "clipboard" => self.tool_clipboard(a),
            "window" => self.tool_window(a),
            _ => return None,
        })
    }

    /// Before acting on a point planned from an older screen: the element must still be where it was.
    pub(super) fn recheck(&self, e: &Element) -> Result<()> {
        if e.runtime_id.is_empty() {
            return Ok(());
        }
        match self.eyes.live_rect(e) {
            Ok(Some(now)) if super::iou(now, e.rect) >= 0.5 => Ok(()),
            Ok(Some(_)) => bail!("skipped: {} moved since the screen was read; look again and replan", label(e)),
            Ok(None) => bail!("skipped: {} is no longer visible; look again (scroll to it) and replan", label(e)),
            Err(_) => bail!("skipped: {} is gone from the screen; look again and replan", label(e)),
        }
    }

    fn tool_drag(&mut self, a: &Value) -> Result<String> {
        let coords = Coords::parse(&a["coords"])?;
        let (from, from_el) = self.point_of(&a["from"], coords)?;
        let (to, to_el) = self.point_of(&a["to"], coords)?;
        let mut points = vec![from];
        for p in a["path"].as_array().into_iter().flatten() {
            points.push(self.point_of(p, coords)?.0);
        }
        points.push(to);
        let button = button_arg(&a["button"]);
        let mods = Modifier::parse(a["modifiers"].as_str().unwrap_or(""))?;
        let style = DragStyle::named(a["speed"].as_str().unwrap_or(""), a["hold_ms"].as_u64().unwrap_or(0).min(5000));
        let what = match (&from_el, &to_el) {
            (Some(f), Some(t)) => format!("{} onto {}", label(f), label(t)),
            (Some(f), None) => format!("{} to ({}, {})", label(f), to.0, to.1),
            _ => format!("from ({}, {}) to ({}, {})", from.0, from.1, to.0, to.1),
        };
        self.check(foxy_guard::classify_drag(from_el.as_ref(), to_el.as_ref(), &self.scene), &format!("drag {what}"))?;
        if let Some(e) = &from_el {
            self.recheck(e)?;
        }
        self.start_driving(Pose::Type, &format!("Dragging {what}"));
        // The pixels around the path, before and after, say whether anything moved (canvases have no elements).
        let area = bounds(&points).inflate(48);
        let before = self.marks();
        let started = Instant::now();
        let mut pixels: (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
        // Foxy's own pen first, for a plain left drag between screen points in the window Foxy works in (drawing,
        // selecting a region): the user keeps the mouse. Drags of elements, and anything in a browser (where a pen
        // drag pans the page unless the page opted out), use the mouse.
        let work = self.desk.as_ref().and_then(|d| d.work());
        let pen_target = pen::top_window_at(from.0, from.1);
        let class = foxy_hands::post::class_of(pen_target);
        let by_pen = self.shared()
            && from_el.is_none()
            && to_el.is_none()
            && !class.starts_with("Chrome_WidgetWin")
            && class != "MozillaWindowClass"
            && button == Button::Left
            && mods.is_empty()
            && work == Some(pen_target)
            && std::env::var_os("FOXY_NO_PEN").is_none()
            && pen::available()
            && points.iter().all(|p| pen::top_window_at(p.0, p.1) == pen_target);
        let mut pen_drag = None;
        if by_pen {
            pixels.0 = foxy_eyes::capture_pixels(area).ok().map(|p| p.0);
            let length: f64 = points.windows(2).map(|w| ((w[1].0 - w[0].0) as f64).hypot((w[1].1 - w[0].1) as f64)).sum();
            let glide_ms = (length * style.ms_per_px).clamp(style.min_ms, style.max_ms);
            let steps = (length / 8.0).ceil().max(1.0);
            let pen_style = pen::PenStyle { step_px: 8.0, step_ms: ((glide_ms / steps) as u64).max(2), settle_ms: style.hold_ms, ..pen::PenStyle::default() };
            let cancel = self.cancel.clone();
            match pen::stroke(pen_target, &points, pen_style, &cancel, &mut |p, _| foxy_hands::ghost::follow(p.0, p.1)) {
                Ok(r) => {
                    std::thread::sleep(Duration::from_millis(60));
                    pixels.1 = foxy_eyes::capture_pixels(area).ok().map(|p| p.0);
                    pen_drag = Some(r);
                }
                Err(e) if e.downcast_ref::<foxy_hands::Cancelled>().is_some() => return Err(e),
                Err(e) => self.host.debug(&format!("drag: the pen couldn't ({e:#}); borrowing the mouse")),
            }
            foxy_hands::ghost::release();
        }
        if pen_drag.is_some() {
        } else if self.shared() {
            self.glide(Gesture::Drag, Route::Borrow, from)?;
            let pts = points.clone();
            let mods2 = mods.clone();
            let result = self.borrowed(true, &format!("drag {what}"), true, |_, flag| {
                if pixels.0.is_none() {
                    pixels.0 = foxy_eyes::capture_pixels(area).ok().map(|p| p.0);
                }
                stroke::drag_path(&pts, button, &mods2, style, flag, &mut |p, _| foxy_hands::ghost::follow(p.0, p.1))?;
                std::thread::sleep(Duration::from_millis(60));
                pixels.1 = foxy_eyes::capture_pixels(area).ok().map(|p| p.0);
                Ok(())
            });
            foxy_hands::ghost::release();
            result?;
        } else {
            pixels.0 = foxy_eyes::capture_pixels(area).ok().map(|p| p.0);
            stroke::drag_path(&points, button, &mods, style, &self.cancel, &mut |_, _| {})?;
            std::thread::sleep(Duration::from_millis(60));
            pixels.1 = foxy_eyes::capture_pixels(area).ok().map(|p| p.0);
        }
        let moved = match pixels {
            (Some(b), Some(after)) if b.len() == after.len() => {
                let n = ink::changed(&b, &after, area.w as usize, area.h as usize, 24).count();
                format!("{n} pixels changed around the path")
            }
            _ => "pixels not compared".into(),
        };
        let seen = self.observe(&before, super::Path::Input);
        let how = match pen_drag {
            Some(r) if r.promoted => " with Foxy's pen (the app moved your cursor along; it was put back)",
            Some(_) => " with Foxy's own pen (your mouse untouched)",
            None => "",
        };
        Ok(format!("dragged {what}{how} in {} ms ({moved}); {seen}", started.elapsed().as_millis()))
    }

    fn tool_hover(&mut self, a: &Value) -> Result<String> {
        let coords = Coords::parse(&a["coords"])?;
        let target = if a["id"].is_u64() { a["id"].clone() } else { a["at"].clone() };
        let (at, el) = self.point_of(&target, coords)?;
        let ms = a["ms"].as_u64().unwrap_or(700).clamp(50, 5000);
        self.check(foxy_guard::classify_hover(), "hover")?;
        if let Some(e) = &el {
            self.recheck(e)?;
        }
        let what = el.as_ref().map_or(format!("({}, {})", at.0, at.1), label);
        self.start_driving(Pose::Curious, &format!("Hovering {what}"));
        let names: std::collections::HashSet<String> = self.scene.elements.iter().map(|e| e.name.clone()).collect();
        if !self.shared() {
            foxy_hands::move_to(at.0, at.1, &self.cancel)?;
            std::thread::sleep(Duration::from_millis(ms));
            self.look()?;
        } else {
            self.glide(Gesture::Hover, Route::Borrow, at)?;
            // A tooltip or hover menu lasts only while the pointer stays: read the screen before giving it back.
            let result = self.borrowed(true, &format!("hover {what}"), true, |run, flag| {
                stroke::hover_now(at.0, at.1, ms, flag)?;
                run.look()
            });
            foxy_hands::ghost::release();
            result?;
        }
        let new: Vec<String> = self
            .scene
            .elements
            .iter()
            .filter(|e| !e.name.trim().is_empty() && !names.contains(&e.name))
            .take(12)
            .map(|e| format!("{} \"{}\"", e.role, clip(&e.name, 80)))
            .collect();
        Ok(if new.is_empty() {
            format!("hovered {what} for {ms} ms; nothing new appeared in the element table (a tooltip may only show in a screenshot)")
        } else {
            format!("hovered {what} for {ms} ms; while hovering these appeared: {}", new.join(", "))
        })
    }

    fn tool_clipboard(&mut self, a: &Value) -> Result<String> {
        match a["text"].as_str() {
            Some(text) => {
                self.check(foxy_guard::classify_clipboard(Some(text)), "replace the clipboard")?;
                foxy_hands::clipboard::write_text(text)?;
                let back = foxy_hands::clipboard::read_text().ok().flatten();
                Ok(if back.as_deref() == Some(text) {
                    format!("the clipboard now holds {} characters (verified)", text.chars().count())
                } else {
                    "wrote the clipboard (unverified: it reads back differently)".into()
                })
            }
            None => {
                self.check(foxy_guard::classify_clipboard(None), "read the clipboard")?;
                Ok(match foxy_hands::clipboard::read_text()? {
                    Some(t) => format!("the clipboard holds: \"{}\"", clip(&t, 4000)),
                    None => "the clipboard holds no text".into(),
                })
            }
        }
    }

    fn tool_window(&mut self, a: &Value) -> Result<String> {
        use foxy_hands::{Placement, Snap};
        let h = match a["title"].as_str() {
            Some(t) => foxy_hands::find_window(t)?.0,
            None => self.work_window().ok_or_else(|| anyhow!("no window to place; give its title"))?,
        };
        let n = |k: &str| a[k].as_f64().map(|v| v.round() as i32);
        let action = a["action"].as_str().unwrap_or("").trim().to_lowercase();
        let placement = match action.as_str() {
            "maximize" | "maximise" => Placement::Maximize,
            "minimize" | "minimise" => Placement::Minimize,
            "restore" => Placement::Restore,
            "move" => Placement::Move(n("x").ok_or_else(|| anyhow!("move needs x and y"))?, n("y").ok_or_else(|| anyhow!("move needs x and y"))?),
            "resize" => Placement::Resize(n("w").ok_or_else(|| anyhow!("resize needs w and h"))?, n("h").ok_or_else(|| anyhow!("resize needs w and h"))?),
            "place" | "exact" => match (n("x"), n("y"), n("w"), n("h")) {
                (Some(x), Some(y), Some(w), Some(hh)) => Placement::Exact(Rect::new(x, y, w, hh)),
                _ => bail!("place needs x, y, w and h"),
            },
            "snap" => Placement::Snap(Snap::parse(a["to"].as_str().unwrap_or("")).ok_or_else(|| anyhow!("snap to: left, right, top, bottom, top-left, top-right, bottom-left, bottom-right or center"))?),
            other => bail!("window action \"{other}\": use move, resize, place, snap, maximize, minimize or restore"),
        };
        self.check(foxy_guard::classify_window(), &format!("{action} the window"))?;
        let r = foxy_hands::place_window(h, placement)?;
        Ok(format!("the window is now at {},{} {}x{} (verified)", r.x, r.y, r.w, r.h))
    }

    fn work_window(&mut self) -> Option<isize> {
        self.shared_window().or_else(|| Some(foxy_hands::foreground_top()).filter(|&h| h != 0))
    }

    fn tool_guide(&mut self, a: &Value) -> Result<String> {
        let src = a["show"].as_str().ok_or_else(|| anyhow!("guide needs show: the marks to draw"))?;
        let coords = Coords::parse(&a["coords"])?;
        let ttl = Duration::from_secs_f64(a["seconds"].as_f64().unwrap_or(20.0).clamp(1.0, 120.0));
        self.check(foxy_guard::classify_hover(), "show marks")?;
        let spot = |run: &Run, s: Spot| -> Result<((i32, i32), Option<Rect>)> {
            match s {
                Spot::At(x, y) => Ok((run.convert(x, y, coords)?, None)),
                Spot::Id(id) => {
                    let e = run.scene.element(id).ok_or_else(|| anyhow!("there is no element #{id} on the current screen"))?;
                    Ok((e.rect.center(), Some(e.rect)))
                }
            }
        };
        let mut marks = Vec::new();
        let mut cleared = false;
        for cmd in parse_guide(src)? {
            match cmd {
                GuideCmd::Clear => {
                    foxy_core::ghost::ink::clear();
                    cleared = true;
                }
                GuideCmd::Point(s, label) => marks.push(Mark::Point { at: spot(self, s)?.0, label }),
                GuideCmd::Circle(s, r, label) => {
                    let (c, rect) = spot(self, s)?;
                    let radius = match (r, rect) {
                        (Some(r), _) => self.length(r, coords).max(4),
                        (None, Some(rect)) => (rect.w.max(rect.h) / 2 + 8).max(16),
                        (None, None) => 28,
                    };
                    marks.push(Mark::Circle { center: c, radius, label });
                }
                GuideCmd::Arrow(from, to, label) => {
                    let (t, rect) = spot(self, to)?;
                    let f = match from {
                        Some(f) => spot(self, f)?.0,
                        // Pointing at an element: from up-left of it, ending at its edge.
                        None => (t.0 - 140, t.1 - 110),
                    };
                    let tip = match rect {
                        Some(r) if from.is_none() => (r.x.max(t.0 - r.w / 2), r.y.max(t.1 - r.h / 2)),
                        _ => t,
                    };
                    marks.push(Mark::Arrow { from: f, to: tip, label });
                }
                GuideCmd::Highlight(area, label) => {
                    let rect = match area {
                        Area::Id(id) => self.scene.element(id).ok_or_else(|| anyhow!("there is no element #{id} on the current screen"))?.rect.inflate(4),
                        Area::Rect(x, y, w, h) => self.rect_of(&serde_json::json!([x, y, w, h]), coords)?,
                    };
                    marks.push(Mark::Highlight { rect, label });
                }
            }
        }
        let n = marks.len();
        if n > 0 {
            foxy_core::ghost::ink::add(marks, ttl);
        }
        Ok(match (n, cleared) {
            (0, _) => "cleared the marks".into(),
            (n, _) => format!("showing {n} mark(s) on screen for {} s (nothing was clicked)", ttl.as_secs()),
        })
    }

    fn tool_draw(&mut self, a: &Value) -> Result<String> {
        if let Some(q) = a["find"].as_str() {
            // A library lookup: nothing is drawn.
            return Ok(paint::lookup(q));
        }
        let painting = a["scene"].as_str().is_some_and(|s| !s.trim().is_empty()) || (a["svg"].is_string() && a["commands"].is_null());
        let default = if painting { "paint" } else { "strokes" };
        let mode = a["mode"].as_str().filter(|m| !m.trim().is_empty()).unwrap_or(default).trim().to_lowercase();
        self.check(foxy_guard::classify_draw(&self.scene), "draw")?;
        match mode.as_str() {
            "overlay" | "guide" => self.draw_overlay(a),
            "image" | "paste" | "picture" => self.draw_picture(a),
            "paint" | "scene" => self.draw_paint(a),
            "strokes" => self.draw_strokes(a),
            other => bail!("draw mode \"{other}\": use paint (scene or svg), strokes, image or overlay"),
        }
    }

    /// The canvas the model named (`canvas`: an id or [x, y, w, h] in `coords`), if any.
    fn named_canvas(&self, a: &Value) -> Result<Option<Rect>> {
        if a["canvas"].is_null() {
            return Ok(None);
        }
        Ok(Some(self.rect_of(&a["canvas"], Coords::parse(&a["coords"])?)?))
    }

    /// Finds the drawing surface on the screen as it is now: the largest plain area (blank paper) inside the
    /// element that looks like a canvas, else inside the window. Needs the window visible (inside a borrow).
    fn find_canvas(&self, named: Option<Rect>) -> Rect {
        if let Some(r) = named {
            return r;
        }
        let region = canvas_element(&self.scene.elements).map(|e| e.rect).unwrap_or_else(|| self.work_rect());
        let region = clip_rect(region, foxy_eyes::virtual_screen());
        if let Ok((px, got)) = foxy_eyes::capture_pixels(region)
            && let Some((x, y, w, h)) = ink::plain_area(&px, got.w as usize, got.h as usize, 8)
            && w >= 120
            && h >= 90
        {
            return Rect::new(got.x + x as i32, got.y + y as i32, w as i32, h as i32);
        }
        region.inflate(-24)
    }

    /// Applies a pen through UI Automation (no mouse): tool, colour and size controls found by name.
    fn apply_pen(&mut self, pen: &Pen) -> Vec<String> {
        let mut notes = Vec::new();
        let _ = self.look();
        if let Some(tool) = &pen.tool {
            match find_tool(&self.scene.elements, tool).cloned() {
                Some(e) => match self.eyes.invoke(&e) {
                    Ok(_) => notes.push(format!("tool {}", label(&e))),
                    Err(err) => notes.push(format!("couldn't pick the {tool} tool ({err:#})")),
                },
                None => notes.push(format!("no {tool} tool found on screen; drew with the current one")),
            }
        }
        if let Some(rgb) = pen.rgb() {
            let _ = self.look();
            match find_colour(&self.scene.elements, rgb).map(|(e, d)| (e.clone(), d)) {
                Some((e, d)) => match self.eyes.invoke(&e) {
                    Ok(_) if d < 8.0 => notes.push(format!("colour {}", label(&e))),
                    Ok(_) => notes.push(format!("colour {} (the closest in the palette)", label(&e))),
                    Err(err) => notes.push(format!("couldn't pick the colour ({err:#})")),
                },
                None => notes.push("no palette colour found on screen; drew with the current colour".into()),
            }
        }
        if let Some(size) = pen.size {
            let _ = self.look();
            let slider = self
                .scene
                .elements
                .iter()
                .find(|e| e.level.is_some() && SIZE_NAMES.iter().any(|n| e.name.trim().eq_ignore_ascii_case(n)))
                .cloned();
            if let Some(s) = slider {
                match self.eyes.set_value(&s, &format!("{size}")) {
                    Ok(_) => notes.push(format!("size {size}")),
                    Err(err) => notes.push(format!("couldn't set the size ({err:#})")),
                }
            }
        }
        notes
    }

    /// Selects a drawing tool when the app shows one and the drawing names none (Paint may be on the selection
    /// tool, which would make rectangles instead of lines).
    fn default_tool(&mut self) -> Option<String> {
        let _ = self.look();
        let app = self.scene.process.to_lowercase();
        if !app.contains("mspaint") && !app.contains("paint") {
            return None;
        }
        let e = find_tool(&self.scene.elements, "brush").or_else(|| find_tool(&self.scene.elements, "pencil")).cloned()?;
        self.eyes.invoke(&e).ok().map(|_| format!("tool {}", label(&e)))
    }

    /// Finds the canvas and plans a Foxy Ink drawing into it (needs the canvas visible).
    fn ink_prepare(&mut self, play: &mut Playback, drawing: &Drawing, speed: Speed, named: Option<Rect>) -> Result<()> {
        std::thread::sleep(Duration::from_millis(60));
        let canvas = self.find_canvas(named);
        let fit = Fit::new(drawing.view, (canvas.x as f64, canvas.y as f64, canvas.w as f64, canvas.h as f64), (canvas.w.min(canvas.h) as f64 * 0.04).max(12.0));
        let from = foxy_core::ghost::target().map_or((canvas.x as f64, canvas.y as f64), |p| (p.0 as f64, p.1 as f64));
        play.ops = drawing.plan(fit, 0.6, 400.0, from)?;
        let strokes: Vec<Vec<Pt>> = play.ops.iter().filter_map(|o| if let Op::Stroke(s) = o { Some(s.clone()) } else { None }).collect();
        let ms = speed.estimate_ms(&strokes);
        if ms > 90_000 {
            bail!("this drawing would take about {} s; simplify it (fewer, longer strokes) or use mode image", ms / 1000);
        }
        play.before = foxy_eyes::capture_pixels(canvas).ok().map(|p| p.0);
        play.canvas = Some(canvas);
        if !play.ops.iter().any(|o| matches!(o, Op::Pen(p) if p.tool.is_some())) {
            play.notes.extend(self.default_tool());
        }
        Ok(())
    }

    /// Plays a planned Foxy Ink drawing with Foxy's own pen, leaving the user's mouse alone, as far as the pen can
    /// reach (another window over the canvas, or a Windows without pen injection, stops it; the borrowed mouse
    /// plays the rest).
    fn ink_with_pen(&mut self, play: &mut Playback, speed: Speed) -> Result<()> {
        let window = self.desk.as_ref().and_then(|d| d.work()).unwrap_or_else(|| self.eyes.window());
        let cancel = self.cancel.clone();
        let style = pen::PenStyle { step_ms: speed.step_ms.max(2), step_px: speed.step_px.max(2.0), settle_ms: speed.settle_ms.max(6), ..pen::PenStyle::default() };
        // The first long stroke proves the pen paints here: a web page that lets the browser pan with a pen
        // (no `touch-action: none`) cancels the stroke after a few moves.
        let mut proven = false;
        while play.next < play.ops.len() {
            match play.ops[play.next].clone() {
                Op::Pen(p) => {
                    if p.tool.is_some() {
                        play.tool = p.tool.clone();
                    }
                    let notes = self.apply_pen(&p);
                    play.notes.extend(notes);
                }
                Op::Stroke(s) => {
                    let pts = ink::pixels(&s);
                    let length: f64 = pts.windows(2).map(|w| ((w[1].0 - w[0].0) as f64).hypot((w[1].1 - w[0].1) as f64)).sum();
                    let probe = (!proven && length >= 80.0).then(|| bounds(&pts).inflate(6));
                    let before = probe.and_then(|r| foxy_eyes::capture_pixels(r).ok());
                    match pen::stroke(window, &pts, style, &cancel, &mut |p, _| foxy_hands::ghost::follow(p.0, p.1)) {
                        Ok(r) => {
                            play.promoted |= r.promoted;
                            if let (Some(area), Some((b, _))) = (probe, before) {
                                std::thread::sleep(Duration::from_millis(80));
                                let n = foxy_eyes::capture_pixels(area).map_or(0, |(a, _)| ink::changed(&b, &a, area.w as usize, area.h as usize, 24).count());
                                if (n as f64) < length * 0.4 {
                                    self.host.debug(&format!("draw: the pen's first long stroke left {n} pixels for {length:.0} px of path; the real mouse plays the rest"));
                                    // A browser still finishing the pan it started swallows the next mouse strokes.
                                    std::thread::sleep(Duration::from_millis(600));
                                    return Ok(());
                                }
                                proven = true;
                            }
                            play.pen += 1;
                        }
                        Err(e) if e.downcast_ref::<foxy_hands::Cancelled>().is_some() => return Err(e),
                        Err(e) => {
                            self.host.debug(&format!("draw: the pen stopped ({e:#}); the real mouse plays the rest"));
                            return Ok(());
                        }
                    }
                }
                Op::Fill(at) => {
                    let (x, y) = (at.0.round() as i32, at.1.round() as i32);
                    if pen::top_window_at(x, y) != window {
                        return Ok(());
                    }
                    let bucket = Pen { tool: Some("fill".into()), ..Pen::default() };
                    let notes = self.apply_pen(&bucket);
                    play.notes.extend(notes);
                    foxy_hands::ghost::follow(x, y);
                    foxy_hands::ghost::tap();
                    if pen::tap(window, x, y, &cancel).is_err() {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(80));
                    let back = Pen { tool: Some(play.tool.clone().unwrap_or_else(|| "brush".into())), ..Pen::default() };
                    let notes = self.apply_pen(&back);
                    play.notes.extend(notes);
                }
            }
            play.next += 1;
        }
        Ok(())
    }

    fn draw_strokes(&mut self, a: &Value) -> Result<String> {
        let drawing = Drawing::parse(a["commands"].as_str().ok_or_else(|| anyhow!("draw needs commands (Foxy Ink)"))?)?;
        let speed = Speed::named(a["speed"].as_str().unwrap_or(""));
        let named = self.named_canvas(a)?;
        let pen_width = 3.0;
        self.start_driving(Pose::Type, "Drawing");
        let started = Instant::now();
        let mut play = Playback::default();
        let shared = self.shared();
        // Foxy's own pen first: the user keeps the mouse. What it can't reach, the borrowed mouse plays below.
        let mut pen_done = false;
        if shared && pen::available() && std::env::var_os("FOXY_NO_PEN").is_none() {
            let r = self.ink_prepare(&mut play, &drawing, speed, named).and_then(|_| self.ink_with_pen(&mut play, speed));
            if let Err(e) = r {
                foxy_hands::ghost::release();
                return Err(e);
            }
            if play.canvas.is_some() && play.next >= play.ops.len() {
                std::thread::sleep(Duration::from_millis(120));
                play.after = play.canvas.and_then(|c| foxy_eyes::capture_pixels(c).ok().map(|p| p.0));
                pen_done = true;
            }
        }
        // Everything that needs the canvas visible happens inside the borrow: find it, capture it, draw, capture
        // again. Interrupted, the next try resumes at the next stroke.
        let mut body = |run: &mut Run, flag: &AtomicBool| -> Result<()> {
            if play.canvas.is_none() {
                run.ink_prepare(&mut play, &drawing, speed, named)?;
            }
            while play.next < play.ops.len() {
                match play.ops[play.next].clone() {
                    Op::Pen(p) => {
                        if p.tool.is_some() {
                            play.tool = p.tool.clone();
                        }
                        let notes = run.apply_pen(&p);
                        play.notes.extend(notes);
                    }
                    Op::Stroke(s) => {
                        stroke::stroke(&s, Button::Left, &[], speed, flag, &mut |p, _| {
                            if shared {
                                foxy_hands::ghost::follow(p.0, p.1);
                            }
                        })?;
                    }
                    Op::Fill(at) => {
                        let bucket = Pen { tool: Some("fill".into()), ..Pen::default() };
                        let notes = run.apply_pen(&bucket);
                        play.notes.extend(notes);
                        let (x, y) = (at.0.round() as i32, at.1.round() as i32);
                        if shared {
                            foxy_hands::ghost::follow(x, y);
                            foxy_hands::ghost::tap();
                        }
                        foxy_hands::click_now(x, y, Button::Left, 1, &[], flag)?;
                        std::thread::sleep(Duration::from_millis(80));
                        let back = Pen { tool: Some(play.tool.clone().unwrap_or_else(|| "brush".into())), ..Pen::default() };
                        let notes = run.apply_pen(&back);
                        play.notes.extend(notes);
                    }
                }
                play.next += 1;
            }
            std::thread::sleep(Duration::from_millis(120));
            if let Some(c) = play.canvas {
                play.after = foxy_eyes::capture_pixels(c).ok().map(|p| p.0);
            }
            Ok(())
        };
        if shared {
            if let Some(c) = named {
                self.glide(Gesture::Draw, Route::Borrow, c.center())?;
            }
            let r = if pen_done { Ok(()) } else { self.borrowed(true, "draw", true, &mut body).map(|_| ()) };
            foxy_hands::ghost::release();
            r?;
        } else {
            let cancel = self.cancel.clone();
            body(self, &cancel)?;
        }
        let canvas = play.canvas.unwrap_or_default();
        let strokes: Vec<Vec<Pt>> = play.ops.iter().filter_map(|o| if let Op::Stroke(s) = o { Some(s.clone()) } else { None }).collect();
        let fills = play.ops.iter().filter(|o| matches!(o, Op::Fill(_))).count();
        let check = match (&play.before, &play.after) {
            (Some(b), Some(after)) if b.len() == after.len() => {
                let (w, h) = (canvas.w as usize, canvas.h as usize);
                let drawn = ink::changed(b, after, w, h, 40);
                let intended = ink::rasterize(&strokes, (canvas.x as f64, canvas.y as f64), w, h, pen_width);
                let s = ink::score(&intended, &drawn, 4);
                self.host.debug(&format!("draw: recall {:.3} precision {:.3} iou {:.3}", s.recall, s.precision, s.iou));
                describe_score(s, fills)
            }
            _ => "unverified: couldn't capture the canvas to compare".into(),
        };
        // Fills switch to the bucket and back: say each pen setting once.
        let mut seen = std::collections::HashSet::new();
        play.notes.retain(|n| seen.insert(n.clone()));
        let notes = if play.notes.is_empty() { String::new() } else { format!(" [{}]", play.notes.join("; ")) };
        let how = match (play.pen, strokes.len()) {
            (0, _) => "with the real mouse".to_string(),
            (p, n) if p >= n => "with Foxy's own pen (your mouse stayed free)".to_string(),
            (p, n) => format!("{p} with Foxy's own pen, {} with the real mouse", n - p),
        };
        Ok(format!(
            "drew {} strokes{} on the canvas at {},{} {}x{} in {:.1} s {how}{notes}; {check}",
            strokes.len(),
            if fills > 0 { format!(" and {fills} fills") } else { String::new() },
            canvas.x,
            canvas.y,
            canvas.w,
            canvas.h,
            started.elapsed().as_secs_f64()
        ))
    }

    fn draw_overlay(&mut self, a: &Value) -> Result<String> {
        let drawing = Drawing::parse(a["commands"].as_str().ok_or_else(|| anyhow!("draw needs commands (Foxy Ink)"))?)?;
        let area = self.named_canvas(a)?.unwrap_or_else(|| self.work_rect());
        let fit = Fit::new(drawing.view, (area.x as f64, area.y as f64, area.w as f64, area.h as f64), 8.0);
        let ops = drawing.plan(fit, 0.8, 100_000.0, (area.x as f64, area.y as f64))?;
        let marks: Vec<Mark> = ops
            .into_iter()
            .filter_map(|o| if let Op::Stroke(s) = o { Some(Mark::Stroke { points: ink::pixels(&s) }) } else { None })
            .collect();
        let n = marks.len();
        let ttl = Duration::from_secs_f64(a["seconds"].as_f64().unwrap_or(30.0).clamp(1.0, 120.0));
        foxy_core::ghost::ink::add(marks, ttl);
        Ok(format!("showing {n} strokes on Foxy's overlay for {} s (nothing in any app was touched)", ttl.as_secs()))
    }

    fn draw_picture(&mut self, a: &Value) -> Result<String> {
        let svg = a["svg"].as_str().ok_or_else(|| anyhow!("mode image needs svg: a complete <svg> document"))?;
        let area = self.named_canvas(a)?.unwrap_or_else(|| self.work_rect().inflate(-80));
        let pic = foxy_hands::picture::render_svg(svg, area.w.max(64) as u32, area.h.max(64) as u32)?;
        self.start_driving(Pose::Type, "Pasting a picture");
        let started = Instant::now();
        let mut restored = None;
        let mut changed = None;
        let mut body = |run: &mut Run, flag: &AtomicBool| -> Result<()> {
            let canvas = run.find_canvas(None);
            let before = foxy_eyes::capture_pixels(canvas).ok();
            restored = Some(foxy_hands::clipboard::paste_picture(Some(foxy_hands::foreground_top()), &pic, flag)?);
            std::thread::sleep(Duration::from_millis(150));
            if let (Some((b, r)), Ok((after, _))) = (before, foxy_eyes::capture_pixels(canvas)) {
                changed = Some(ink::changed(&b, &after, r.w as usize, r.h as usize, 24).count());
            }
            Ok(())
        };
        if self.shared() {
            self.borrowed(true, "paste the picture", false, &mut body)?;
        } else {
            let cancel = self.cancel.clone();
            body(self, &cancel)?;
        }
        let clip_note = match restored {
            Some(foxy_hands::clipboard::Restored::Yes) => "your clipboard was put back",
            Some(foxy_hands::clipboard::Restored::Replaced) => "your clipboard held no text, so it now holds the picture",
            _ => "your clipboard changed meanwhile and was left as is",
        };
        let seen = match changed {
            Some(n) if n > 50 => format!("verified: {n} pixels of the canvas changed"),
            Some(_) => "unverified: the canvas didn't change; is the canvas app in front and accepting pastes?".into(),
            None => "unverified".into(),
        };
        Ok(format!(
            "pasted a {}x{} picture in {} ms ({clip_note}); {seen}. In Paint it stays selected at the top-left: drag it to place it, then click outside it",
            pic.w,
            pic.h,
            started.elapsed().as_millis()
        ))
    }
}

/// `r` clipped to `to` (`r` itself when they don't overlap).
fn clip_rect(r: Rect, to: Rect) -> Rect {
    let (x0, y0) = (r.x.max(to.x), r.y.max(to.y));
    let (x1, y1) = ((r.x + r.w).min(to.x + to.w), (r.y + r.h).min(to.y + to.h));
    if x1 > x0 && y1 > y0 { Rect::new(x0, y0, x1 - x0, y1 - y0) } else { r }
}

/// Runs one tool call outside a task, exactly as the agent would inside one with the shared cursor and `window`
/// as Foxy's window: for live tests and benchmarks of the hands (typing torture tests, drawing runs). The guard
/// still checks the call; anything needing approval is refused by `host`'s answer.
pub fn run_tool(eyes: &mut foxy_eyes::Eyes, host: &dyn super::Host, takeover: &foxy_guard::Takeover, window: isize, name: &str, args: Value) -> Result<String> {
    takeover.share(true);
    let mut desk = super::Desk::new();
    desk.set(window);
    let pulse = super::pulse::Pulse::new(host);
    let mut run = Run {
        eyes,
        host,
        takeover,
        cancel: takeover.token(),
        desk: Some(desk),
        scene: foxy_core::Scene::default(),
        last_calls: Vec::new(),
        read_only: false,
        want_shot: false,
        want_zoom: None,
        shot: None,
        vision: true,
        looked: false,
        fresh: false,
        acted_at: None,
        pulse: &pulse,
        pause_given_up: std::cell::Cell::new(false),
        web: super::web::Web::new(false),
        shots: 0,
    };
    run.look()?;
    run.hands_out();
    let call = crate::llm::ToolCall { id: "test".into(), name: name.into(), arguments: args };
    let out = run.execute(&call);
    foxy_core::ghost::hide();
    out
}

/// The bounding box of points.
fn bounds(points: &[(i32, i32)]) -> Rect {
    let (x0, y0) = points.iter().fold((i32::MAX, i32::MAX), |a, p| (a.0.min(p.0), a.1.min(p.1)));
    let (x1, y1) = points.iter().fold((i32::MIN, i32::MIN), |a, p| (a.0.max(p.0), a.1.max(p.1)));
    Rect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_shows_only_for_real_mouse_actions() {
        use Gesture::*;
        let all = [
            Click, TypeClickingField, Type, Keys, HoldKeys, Scroll, Drag, Draw, DrawOnOverlay, PastePicture, Hover,
            SetValue, Launch, Focus, Window, Clipboard, Guide, Wait,
        ];
        let mouse = [Click, TypeClickingField, Scroll, Drag, Draw, Hover];
        for g in all {
            for route in [Route::Uia, Route::Message, Route::BorrowGlobal] {
                assert!(!shows_pointer(g, route), "{g:?} through {route:?} never shows the pointer");
            }
            assert_eq!(shows_pointer(g, Route::Borrow), mouse.contains(&g), "{g:?} with borrowed input");
        }
    }

    #[test]
    fn guide_commands_follow_freefalls_grammar_and_more() {
        let cmds = parse_guide("point 120 340 \"Click Save\"; circle #12\narrow 10 20 300 400 \"here\"\nhighlight 1 2 3 4; clear").unwrap();
        assert_eq!(cmds[0], GuideCmd::Point(Spot::At(120.0, 340.0), "Click Save".into()));
        assert_eq!(cmds[1], GuideCmd::Circle(Spot::Id(12), None, String::new()));
        assert_eq!(cmds[2], GuideCmd::Arrow(Some(Spot::At(10.0, 20.0)), Spot::At(300.0, 400.0), "here".into()));
        assert_eq!(cmds[3], GuideCmd::Highlight(Area::Rect(1.0, 2.0, 3.0, 4.0), String::new()));
        assert_eq!(cmds[4], GuideCmd::Clear);
        assert_eq!(parse_guide("arrow #7 \"Settings\"").unwrap()[0], GuideCmd::Arrow(None, Spot::Id(7), "Settings".into()));
        assert_eq!(parse_guide("circle 5 6 30").unwrap()[0], GuideCmd::Circle(Spot::At(5.0, 6.0), Some(30.0), String::new()));
        assert!(parse_guide("click 1 2").is_err(), "guide never clicks");
        assert!(parse_guide("point x y").is_err());
        assert!(parse_guide("  ").is_err());
    }

    #[test]
    fn grid_points_span_the_window() {
        let r = Rect::new(100, 50, 1000, 500);
        assert_eq!(grid_point(r, 0.0, 0.0), (100, 50));
        assert_eq!(grid_point(r, 1000.0, 1000.0), (1100, 550));
        assert_eq!(grid_point(r, 500.0, 500.0), (600, 300));
        assert_eq!(grid_point(r, 2000.0, -5.0), (1100, 50), "clamped to the window");
    }

    fn el(id: u32, role: &str, name: &str) -> Element {
        Element { id, role: role.into(), name: name.into(), rect: Rect::new(0, 0, 20, 20), enabled: true, ..Default::default() }
    }

    #[test]
    fn paint_tools_and_colours_are_found_by_their_french_or_english_names() {
        let scene = vec![
            el(1, "button", "Crayon"),
            el(2, "radio", "Pinceaux"),
            el(3, "button", "Remplissage"),
            el(4, "listitem", "Noir"),
            el(5, "listitem", "Rouge"),
            el(6, "listitem", "Jaune"),
            el(7, "listitem", "Bleu indigo"),
            el(8, "button", "Gomme"),
        ];
        assert_eq!(find_tool(&scene, "pencil").unwrap().id, 1);
        assert_eq!(find_tool(&scene, "brush").unwrap().id, 2);
        assert_eq!(find_tool(&scene, "fill").unwrap().id, 3);
        assert_eq!(find_tool(&scene, "eraser").unwrap().id, 8);
        assert!(find_tool(&scene, "spray").is_none());
        assert_eq!(find_colour(&scene, (255, 0, 0)).unwrap().0.id, 5);
        assert_eq!(find_colour(&scene, (250, 220, 10)).unwrap().0.id, 6, "closest palette colour");
        let mut paint = scene.clone();
        paint.push(el(9, "listitem", "Violet"));
        assert_eq!(find_colour(&paint, ink_blue()).unwrap().0.id, 7, "blue is Paint's \"Bleu indigo\", not the nearby violet");
        let english = vec![el(1, "listitem", "Red"), el(2, "listitem", "Black")];
        assert_eq!(find_colour(&english, (0, 0, 0)).unwrap().0.id, 2);
    }

    fn ink_blue() -> (u8, u8, u8) {
        foxy_hands::ink::parse_color("blue").unwrap()
    }

    #[test]
    fn a_named_canvas_wins_over_the_rest() {
        let mut scene = vec![el(1, "group", "Toolbar"), el(2, "group", "Utilisation de l’outil Pinceau sur la zone de dessin")];
        scene[1].rect = Rect::new(200, 300, 1200, 600);
        assert_eq!(canvas_element(&scene).unwrap().id, 2);
        scene[1].rect = Rect::new(0, 0, 50, 50);
        assert!(canvas_element(&scene).is_none(), "too small to be a canvas");
    }

    #[test]
    fn drawing_checks_read_plainly() {
        let good = ink::Score { recall: 0.95, precision: 0.9, iou: 0.8 };
        assert!(describe_score(good, 0).starts_with("verified"));
        let empty = ink::Score { recall: 0.05, precision: 1.0, iou: 0.05 };
        assert!(describe_score(empty, 0).contains("almost nothing"));
        let fills = ink::Score { recall: 0.9, precision: 0.2, iou: 0.2 };
        assert!(describe_score(fills, 2).starts_with("verified"), "fills don't count against precision");
    }
}
