//! Painting a picture for real in a canvas app: a scene (Foxy's art library, laid out by Foxy) or an SVG becomes a
//! flat target at the canvas's size, the planner (`foxy_hands::paint`) turns it into outlines and bucket fills
//! colour by colour, and Foxy plays them: with the real mouse in Paint, whose bucket needs pixel-exact outlines, with
//! his own pen elsewhere (the user keeps the mouse). Exact colours come from the
//! app's Edit colours dialog (Paint: its hex field, through UI Automation). Then he compares the canvas with the
//! target and repaints what is off, at most twice, with no model call. The last scene of each canvas window is
//! remembered, so an edit ("make it more colourful", "add a tree") repaints only what changed.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_core::{Element, Pose, Rect};
use foxy_hands::art::{self, Scene};
use foxy_hands::paint::{self, Image, PlanOptions, Rgb, Step, Target};
use foxy_hands::pen::{self, Covered, PenStyle};
use foxy_hands::{Button, ink};
use serde_json::Value;

use super::super::{Run, label};
use super::{SIZE_NAMES, canvas_element, clip_rect, find_colour, find_tool};

/// The last scene painted in each canvas window, for edits.
static MEMORY: Mutex<Option<HashMap<isize, String>>> = Mutex::new(None);

/// Names of the button that opens the exact-colour dialog.
const EDIT_COLOURS: &[&str] = &["modifier les couleurs", "edit colors", "edit colours", "farben bearbeiten", "editar colores", "modifica colori"];
/// Names of the undo button.
const UNDO: &[&str] = &["annuler", "undo", "rückgängig", "deshacer", "annulla", "desfazer"];
/// Colours a painting uses at most (each costs a trip to the colour dialog).
const MAX_COLOURS: usize = 18;
/// The first painting and at most two corrections.
const PASSES: usize = 3;
/// Good enough to stop correcting.
const GOOD: f64 = 0.95;
/// A correction pass must gain at least this much for another one.
const GAIN: f64 = 0.02;

fn remember(window: isize) -> Option<String> {
    MEMORY.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.get(&window).cloned()))
}

fn store(window: isize, scene: &str) {
    if let Ok(mut m) = MEMORY.lock() {
        m.get_or_insert_with(HashMap::new).insert(window, scene.to_string());
    }
}

/// The app's controls a painting needs.
#[derive(Clone, Default)]
struct Kit {
    window: isize,
    canvas: Rect,
    pencil: Option<Element>,
    bucket: Option<Element>,
    edit_colours: Option<Element>,
    /// The current-colour swatch (Paint's "Colour 1"), to check a colour took.
    swatch: Option<Element>,
    undo: Option<Element>,
    /// Palette entries by colour, for apps without an exact-colour dialog.
    palette: Vec<(Element, (u8, u8, u8))>,
}

impl Kit {
    fn exact(&self) -> bool {
        self.edit_colours.is_some()
    }
}

/// Where a painting is.
#[derive(Default)]
struct State {
    steps: Vec<Step>,
    next: usize,
    colour: Option<Rgb>,
    tool: Option<bool>,
    /// The pen can't reach the canvas (covered, or no pen on this Windows): play with the real mouse.
    borrow: bool,
    pen_off: bool,
    sized: bool,
    /// The canvas before the current group of fills, for leak checks.
    before_fill: Option<Image>,
    no_fill: Vec<usize>,
    strokes: usize,
    fills: usize,
    leaks: usize,
    colours: usize,
    promoted: bool,
    by_mouse: usize,
    notes: Vec<String>,
}

fn hex(c: Rgb) -> String {
    format!("#{}", paint::hex(c).trim_start_matches('#'))
}

/// Saves `img` as `<FOXY_PAINT_DUMP>/<name>.png` when that variable names a folder (to see what Foxy saw).
fn dump(name: &str, img: &Image) {
    if let Ok(dir) = std::env::var("FOXY_PAINT_DUMP") {
        let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.png")), paint::png(img).unwrap_or_default());
    }
}

fn capture(r: Rect) -> Result<Image> {
    let (px, got) = foxy_eyes::capture_pixels(r)?;
    Ok(Image::from_bgra(&px, got.w as usize, got.h as usize))
}

impl Run<'_> {
    /// The draw tool with a scene or an SVG: paints it in the canvas app in front (Paint, a web canvas).
    pub(in crate::agent) fn draw_paint(&mut self, a: &Value) -> Result<String> {
        let mut text = a["scene"].as_str().unwrap_or("").trim().to_string();
        if let Some(svg) = a["svg"].as_str().filter(|s| s.contains("<svg")) {
            text = format!("{text}\nsvg {svg}");
        }
        if text.trim().is_empty() {
            bail!("draw needs scene (e.g. \"sky day; ground grass; house; tree; sun\") or svg");
        }
        self.look()?;
        let window = self.eyes.window();
        let previous = remember(window);
        let scene = Scene::parse(&text, previous.as_deref())?;
        let kit = self.paint_kit(window)?;
        // Remembered now, so an edit works even when this painting stops halfway.
        store(window, &scene.text);
        let (w, h) = (kit.canvas.w as usize, kit.canvas.h as usize);
        if w < 40 || h < 40 {
            bail!("the canvas is too small to paint in ({w}x{h}); make the window bigger");
        }
        let svg = scene.to_svg(w as f64, h as f64);
        let img = paint::render_target(&svg, w, h)?;
        let mut target = Target::quantize(&img, MAX_COLOURS);
        if !kit.exact() {
            restrict(&mut target, &kit.palette);
        }
        let regions = paint::regions(&mut target, 12);
        self.start_driving(Pose::Type, "Painting");
        let started = Instant::now();
        // Paint's outlines must be pixel-exact for its bucket, and its pen input is a pixel off now and then (see
        // foxy_hands::pen): there the real mouse paints. Elsewhere Foxy's own pen does, and the mouse stays free.
        let mut st = State { pen_off: kit.exact() || !pen::available(), ..State::default() };
        let mut score = None;
        let mut passes = 0;
        let mut started_at: Option<f64> = None;
        for pass in 0..PASSES {
            let mut canvas = capture(kit.canvas)?;
            dump(&format!("pass{pass}"), &canvas);
            if pass == 0 {
                dump("target", &target.image());
            }
            paint::snap(&mut canvas, &target.palette);
            let now = paint::similarity(&target, &canvas);
            self.host.debug(&format!("paint pass {pass}: canvas {}", now.describe()));
            if pass > 0 && now.score() >= GOOD {
                score = Some(now);
                break;
            }
            // A correction that barely helped won't help a second time.
            if pass > 1 && started_at.is_some_and(|s: f64| now.score() - s < GAIN) {
                score = Some(now);
                break;
            }
            started_at = Some(now.score());
            let opts = PlanOptions { slack_px: if pass == 0 { 6 } else { 2 }, ..PlanOptions::default() };
            let plan = paint::plan(&target, &regions, &canvas, opts, &st.no_fill);
            if plan.steps.is_empty() {
                score = Some(now);
                break;
            }
            if pass == 0 && plan.estimate_ms() > 150_000 {
                bail!("this picture would take about {} s to paint; use fewer things or a simpler SVG", plan.estimate_ms() / 1000);
            }
            passes += 1;
            st.steps = plan.steps;
            st.next = 0;
            st.before_fill = None;
            self.play(&kit, &mut st)?;
            std::thread::sleep(Duration::from_millis(80));
            let mut after = capture(kit.canvas)?;
            paint::snap(&mut after, &target.palette);
            score = Some(paint::similarity(&target, &after));
        }
        foxy_hands::ghost::release();
        let s = score.unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        st.notes.retain(|n| seen.insert(n.clone()));
        let mut notes = scene.notes.clone();
        notes.extend(st.notes.iter().cloned());
        let how = if st.by_mouse > 0 {
            format!("{} strokes needed the real mouse", st.by_mouse)
        } else if st.promoted {
            "Foxy's pen drew (the app moved your cursor along; it was put back)".to_string()
        } else {
            "Foxy's own pen drew; your mouse stayed free".to_string()
        };
        self.host.debug(&format!(
            "paint result: similarity {:.2} (accuracy {:.2}, IoU {:.2}) in {:.1} s, {} colours, {} strokes, {} fills, {} passes, {} leaks, {} by mouse",
            s.score(),
            s.accuracy,
            s.colour_iou,
            started.elapsed().as_secs_f64(),
            st.colours,
            st.strokes,
            st.fills,
            passes,
            st.leaks,
            st.by_mouse
        ));
        let verdict = if s.score() >= 0.9 { "verified" } else if s.score() >= 0.75 { "mostly right" } else { "unverified" };
        Ok(format!(
            "painted {} on the canvas at {},{} {}x{} in {:.1} s: {} colours, {} strokes, {} fills, {} pass(es); {how}; {verdict}: {}{}{}. The scene is remembered: to change it, call draw again with scene \"edit; …\" (e.g. \"edit; vivid; tree; remove cat\")",
            what(&scene),
            kit.canvas.x,
            kit.canvas.y,
            kit.canvas.w,
            kit.canvas.h,
            started.elapsed().as_secs_f64(),
            st.colours,
            st.strokes,
            st.fills,
            passes,
            s.describe(),
            if st.leaks > 0 { format!("; {} fills leaked and were undone", st.leaks) } else { String::new() },
            if notes.is_empty() { String::new() } else { format!(" [{}]", notes.join("; ")) },
        ))
    }

    /// Finds the canvas and the controls a painting needs.
    fn paint_kit(&mut self, window: isize) -> Result<Kit> {
        let els = &self.scene.elements;
        let named = |names: &[&str]| els.iter().find(|e| e.enabled && names.contains(&e.name.trim().to_lowercase().as_str())).cloned();
        let canvas_el = els.iter().find(|e| e.automation_id == "image" && e.rect.w >= 40).or_else(|| canvas_element(els)).cloned();
        let mut kit = Kit {
            window,
            pencil: els.iter().find(|e| e.automation_id == "PencilTool").cloned().or_else(|| find_tool(els, "pencil").cloned()),
            bucket: find_tool(els, "fill").cloned(),
            edit_colours: named(EDIT_COLOURS),
            swatch: els.iter().find(|e| e.role == "radio" && (e.name.starts_with("Couleur 1") || e.name.starts_with("Color 1") || e.name.starts_with("Colour 1") || e.name.starts_with("Farbe 1"))).cloned(),
            undo: named(UNDO),
            palette: els.iter().filter(|e| e.enabled).filter_map(|e| ink::parse_color(&e.name).map(|c| (e.clone(), c))).collect(),
            ..Kit::default()
        };
        kit.canvas = match &canvas_el {
            // Paint's canvas element is the picture itself (the part in view). Its outermost pixels are left alone:
            // a press there may grab a resize handle, and an outline on them may not close.
            Some(e) if e.automation_id == "image" => clip_rect(e.rect, self.scene.window_rect).inflate(-2),
            _ => self.find_canvas(None),
        };
        if kit.pencil.is_none() {
            kit.pencil = find_tool(els, "brush").cloned();
        }
        if kit.canvas.w <= 0 || kit.canvas.h <= 0 {
            bail!("no canvas found in {}; open a drawing app (Paint) first", self.scene.window_title);
        }
        Ok(kit)
    }

    /// Plays `st.steps` from `st.next`: with the pen, or inside one borrow of the real mouse when the pen can't
    /// reach the canvas.
    fn play(&mut self, kit: &Kit, st: &mut State) -> Result<()> {
        let cancel = self.cancel.clone();
        if !st.pen_off {
            self.play_steps(kit, st, &cancel)?;
            if st.next >= st.steps.len() {
                return Ok(());
            }
        }
        // The rest with the real mouse.
        st.borrow = true;
        if self.shared() {
            let r = self.borrowed(true, "paint", true, |run, flag| run.play_steps(kit, st, flag));
            r?;
        } else {
            self.play_steps(kit, st, &cancel)?;
        }
        st.borrow = false;
        Ok(())
    }

    fn play_steps(&mut self, kit: &Kit, st: &mut State, flag: &AtomicBool) -> Result<()> {
        let (ox, oy) = (kit.canvas.x, kit.canvas.y);
        let shared = self.shared();
        let style = PenStyle { step_ms: 2, step_px: 48.0, settle_ms: 6, ..PenStyle::default() };
        while st.next < st.steps.len() {
            let step = st.steps[st.next].clone();
            // The pen can't reach a control or a point (another window covers it): the rest with the mouse.
            let covered = |e: &anyhow::Error| e.downcast_ref::<Covered>().is_some();
            match step {
                Step::Colour(c) => {
                    match self.set_colour(kit, st, c, flag) {
                        Err(e) if !st.borrow && covered(&e) => return Ok(()),
                        r => r?,
                    }
                    st.before_fill = None;
                }
                Step::Pencil => self.pick_tool(kit, st, true)?,
                Step::Bucket => {
                    self.pick_tool(kit, st, false)?;
                    st.before_fill = capture(kit.canvas).ok();
                }
                Step::Stroke(pts) => {
                    let pts: Vec<(i32, i32)> = pts.iter().map(|p| (p.0 + ox, p.1 + oy)).collect();
                    if st.borrow {
                        if !wait_uncovered(kit.window, &pts)
                            && let Some(&at) = pts.iter().find(|p| pen::top_window_at(p.0, p.1) != kit.window)
                        {
                            return Err(Covered { at, by: pen::top_window_at(at.0, at.1) }.into());
                        }
                        // Paint joins every mouse event exactly, even hundreds sent at once (measured): the whole
                        // outline goes in a few batches.
                        foxy_hands::stroke::stroke_points(&pts, 256, 1, flag, &mut |p, _| {
                            if shared {
                                foxy_hands::ghost::follow(p.0, p.1);
                            }
                        })?;
                        st.by_mouse += 1;
                    } else {
                        match pen::stroke(kit.window, &pts, style, flag, &mut |p, _| {
                            if shared {
                                foxy_hands::ghost::follow(p.0, p.1);
                            }
                        }) {
                            Ok(r) => st.promoted |= r.promoted,
                            Err(e) if e.downcast_ref::<Covered>().is_some() => {
                                // The app's own popup (a closing dialog, a tooltip) goes away by itself.
                                if wait_uncovered(kit.window, &pts) {
                                    continue;
                                }
                                let by = e.downcast_ref::<Covered>().map_or(0, |c| c.by);
                                let who = foxy_eyes::list_windows().into_iter().find(|w| w.hwnd == by).map(|w| format!("{} ({})", w.title, w.process));
                                self.host.debug(&format!("paint: {e}, by window {by} {who:?}; continuing with the real mouse"));
                                st.notes.push("another window covered part of the canvas, so Foxy borrowed the mouse".into());
                                return Ok(());
                            }
                            Err(e) if e.downcast_ref::<foxy_hands::Cancelled>().is_some() => return Err(e),
                            Err(e) => {
                                self.host.debug(&format!("paint: the pen failed ({e:#}); using the real mouse"));
                                st.pen_off = true;
                                return Ok(());
                            }
                        }
                    }
                    st.strokes += 1;
                }
                Step::Fill { at, bbox, region, .. } => {
                    let (x, y) = (at.0 + ox, at.1 + oy);
                    if shared {
                        foxy_hands::ghost::follow(x, y);
                        foxy_hands::ghost::tap();
                    }
                    match self.tap_at(kit, st, x, y, flag) {
                        Err(e) if !st.borrow && covered(&e) && wait_uncovered(kit.window, &[(x, y)]) => continue,
                        Err(e) if !st.borrow && covered(&e) => return Ok(()),
                        r => r?,
                    }
                    st.fills += 1;
                    std::thread::sleep(Duration::from_millis(45));
                    self.check_leak(kit, st, bbox, region, flag)?;
                }
            }
            st.next += 1;
        }
        Ok(())
    }

    /// A tap (pen) or click (borrowed mouse) at a screen point of the canvas app.
    fn tap_at(&mut self, kit: &Kit, st: &mut State, x: i32, y: i32, flag: &AtomicBool) -> Result<()> {
        if st.borrow {
            if !wait_uncovered(kit.window, &[(x, y)]) {
                return Err(Covered { at: (x, y), by: pen::top_window_at(x, y) }.into());
            }
            return foxy_hands::click_now(x, y, Button::Left, 1, &[], flag);
        }
        pen::tap(kit.window, x, y, flag).map(|r| st.promoted |= r.promoted)
    }

    /// After a fill: if it spilled out of its region (a gap in an outline), undo it and leave that region to
    /// strokes in the next pass.
    fn check_leak(&mut self, kit: &Kit, st: &mut State, bbox: (i32, i32, i32, i32), region: usize, flag: &AtomicBool) -> Result<()> {
        let Some(before) = st.before_fill.take() else { return Ok(()) };
        let Ok(after) = capture(kit.canvas) else { return Ok(()) };
        if before.px.len() != after.px.len() {
            return Ok(());
        }
        let (x0, y0, x1, y1) = (bbox.0 - 2, bbox.1 - 2, bbox.2 + 2, bbox.3 + 2);
        let outside = (0..after.px.len())
            .filter(|&i| {
                let (x, y) = ((i % after.w) as i32, (i / after.w) as i32);
                (x < x0 || x > x1 || y < y0 || y > y1) && paint::colour_distance(before.px[i], after.px[i]) > 24.0
            })
            .count();
        if outside > 30 {
            self.host.debug(&format!("paint: a fill leaked ({outside} pixels outside its box {bbox:?}, region {region}); undoing it"));
            dump(&format!("leak{}-before", st.leaks), &before);
            dump(&format!("leak{}-after", st.leaks), &after);
            self.undo(kit, st, flag)?;
            std::thread::sleep(Duration::from_millis(60));
            st.leaks += 1;
            st.no_fill.push(region);
            st.before_fill = capture(kit.canvas).ok();
        } else {
            st.before_fill = Some(after);
        }
        Ok(())
    }

    /// Presses a button of the app: through UI Automation (which now and then fails for a moment), else with a
    /// tap of the pen (or a click of the borrowed mouse).
    fn press(&mut self, kit: &Kit, st: &State, el: &Element) -> Result<()> {
        let mut last = None;
        for _ in 0..3 {
            match self.eyes.invoke(el) {
                Ok(_) => return Ok(()),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        let (x, y) = el.rect.center();
        let cancel = self.cancel.clone();
        let tapped = if st.borrow { foxy_hands::click_now(x, y, Button::Left, 1, &[], &cancel) } else { pen::tap(kit.window, x, y, &cancel).map(|_| ()) };
        tapped.map_err(|e| anyhow!("couldn't press {} ({:#}; {e:#})", label(el), last.unwrap_or_else(|| anyhow!("?"))))
    }

    fn undo(&mut self, kit: &Kit, st: &State, flag: &AtomicBool) -> Result<()> {
        if let Some(u) = &kit.undo
            && self.eyes.invoke(u).is_ok()
        {
            return Ok(());
        }
        if st.borrow || foxy_hands::foreground_top() == kit.window {
            return foxy_hands::press_keys_into(kit.window, "ctrl+z", flag);
        }
        bail!("couldn't undo a fill that spilled over (no undo button and the window isn't in front)")
    }

    /// The pencil (outlines) or the bucket (fills), through UI Automation.
    fn pick_tool(&mut self, kit: &Kit, st: &mut State, pencil: bool) -> Result<()> {
        if st.tool == Some(pencil) {
            return Ok(());
        }
        let el = if pencil { kit.pencil.as_ref() } else { kit.bucket.as_ref() };
        let Some(el) = el else {
            if pencil {
                bail!("no pencil or brush tool found on screen");
            }
            // No bucket: fills become strokes in the next pass.
            st.notes.push("no fill tool found, so areas were hatched".into());
            return Ok(());
        };
        self.press(kit, st, el)?;
        st.tool = Some(pencil);
        std::thread::sleep(Duration::from_millis(40));
        if pencil && !st.sized {
            st.sized = true;
            // The thinnest size, so outlines are exact (Paint keeps a size per tool).
            if self.look().is_ok()
                && let Some(slider) = self.scene.elements.iter().find(|e| e.level.is_some() && SIZE_NAMES.iter().any(|n| e.name.trim().eq_ignore_ascii_case(n))).cloned()
                && let Some(level) = slider.level
                && level.value > level.min
            {
                let _ = self.eyes.set_value(&slider, &format!("{}", level.min));
                st.notes.push("set the pencil to its thinnest size".into());
            }
        }
        Ok(())
    }

    /// Makes `c` the current colour: exactly through the Edit colours dialog's hex field, else the nearest palette
    /// colour.
    fn set_colour(&mut self, kit: &Kit, st: &mut State, c: Rgb, flag: &AtomicBool) -> Result<()> {
        if st.colour == Some(c) {
            return Ok(());
        }
        st.colours += 1;
        let Some(edit) = &kit.edit_colours else {
            let (r, g, b) = paint::channels(c);
            match find_colour(&self.scene.elements, (r, g, b)).map(|(e, _)| e.clone()) {
                Some(e) => {
                    self.eyes.invoke(&e)?;
                }
                None => st.notes.push("no palette found, so everything is in the current colour".into()),
            }
            st.colour = Some(c);
            return Ok(());
        };
        for attempt in 0..3 {
            let (x, y) = edit.rect.center();
            // Open the dialog (invoking it through UI Automation would block until the dialog closes).
            if st.borrow {
                foxy_hands::click_now(x, y, Button::Left, 1, &[], flag)?;
            } else {
                // Covered: the caller borrows the mouse from here.
                pen::tap(kit.window, x, y, flag)?;
            }
            let until = Instant::now() + Duration::from_millis(1500);
            let mut set = Err(anyhow!("the Edit colours dialog didn't open"));
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(40));
                set = self.eyes.set_field_and_confirm(kit.window, "HexTextBox", &hex(c), "PrimaryButton");
                if set.is_ok() {
                    break;
                }
            }
            if let Err(e) = set {
                self.host.debug(&format!("paint: colour {} not set (try {attempt}): {e:#}", hex(c)));
                if attempt == 2 {
                    return Err(e.context("Paint's Edit colours dialog didn't open"));
                }
                continue;
            }
            std::thread::sleep(Duration::from_millis(60));
            // The swatch shows the colour once the dialog has closed.
            let ok = kit.swatch.as_ref().is_none_or(|s| {
                let (sx, sy) = s.rect.center();
                (0..6).any(|_| {
                    let got = foxy_eyes::capture_pixels(Rect::new(sx, sy, 1, 1)).ok().map(|(p, _)| paint::rgb(p[2], p[1], p[0]));
                    if got.is_some_and(|g| paint::colour_distance(g, c) <= 6.0) {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                    false
                })
            });
            if ok {
                st.colour = Some(c);
                // The dialog's window lingers over the canvas while it fades out, and takes the next press:
                // wait until it's gone.
                let r = self.scene.window_rect;
                let spots = [kit.canvas.center(), r.center(), (r.x + r.w / 3, r.y + r.h / 2), (r.x + 2 * r.w / 3, r.y + r.h / 2)];
                wait_uncovered(kit.window, &spots);
                std::thread::sleep(Duration::from_millis(60));
                return Ok(());
            }
            self.host.debug(&format!("paint: colour {} didn't show in the swatch (try {attempt})", hex(c)));
        }
        st.notes.push(format!("colour {} may not have taken", hex(c)));
        st.colour = Some(c);
        Ok(())
    }
}

/// Waits up to 0.8 s while a window of the app itself (a closing dialog, a tooltip) covers some of `pts`; true
/// when they are all uncovered now. Another app's window is not waited for.
fn wait_uncovered(window: isize, pts: &[(i32, i32)]) -> bool {
    let pid = foxy_hands::window_process_id(window);
    let until = Instant::now() + Duration::from_millis(800);
    loop {
        let blocker = pts.iter().map(|p| pen::top_window_at(p.0, p.1)).find(|&h| h != window);
        match blocker {
            None => return true,
            Some(h) if foxy_hands::window_process_id(h) != pid || Instant::now() > until => return false,
            Some(_) => std::thread::sleep(Duration::from_millis(30)),
        }
    }
}

/// A target limited to the colours an app's palette has (apps without an exact-colour dialog).
fn restrict(t: &mut Target, palette: &[(Element, (u8, u8, u8))]) {
    if palette.is_empty() {
        return;
    }
    let cols: Vec<Rgb> = palette.iter().map(|(_, c)| paint::rgb(c.0, c.1, c.2)).collect();
    let near = |c: Rgb| cols.iter().copied().min_by(|a, b| paint::colour_distance(*a, c).total_cmp(&paint::colour_distance(*b, c))).unwrap_or(c);
    let mapped: Vec<Rgb> = t.palette.iter().map(|&c| near(c)).collect();
    let mut uniq: Vec<Rgb> = Vec::new();
    for &c in &mapped {
        if !uniq.contains(&c) {
            uniq.push(c);
        }
    }
    let index: Vec<u16> = mapped.iter().map(|c| uniq.iter().position(|u| u == c).unwrap_or(0) as u16).collect();
    for l in t.labels.iter_mut() {
        *l = index[*l as usize];
    }
    t.palette = uniq;
}

/// What a scene shows, in a few words.
fn what(scene: &Scene) -> String {
    let names = scene.summary();
    if names.is_empty() { "the picture".into() } else { names }
}

/// The library lookup the draw tool offers (`find`): matching pictures, or the whole list.
pub(super) fn lookup(query: &str) -> String {
    let q = query.trim();
    if q.is_empty() || q == "*" || q.eq_ignore_ascii_case("all") || q.eq_ignore_ascii_case("list") {
        return art::catalogue();
    }
    let mut out = Vec::new();
    for word in q.split([',', ';']).map(str::trim).filter(|w| !w.is_empty()) {
        let hits: Vec<String> = art::find(word).iter().take(5).map(|a| a.key.replace('-', " ")).collect();
        if hits.is_empty() {
            out.push(format!("{word}: none; close: {}", art::suggest(word, 5).join(", ")));
        } else {
            out.push(format!("{word}: {}", hits.join(", ")));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_go_to_the_dialog_as_hex() {
        assert_eq!(hex(paint::rgb(255, 128, 0)), "#ff8000");
        assert_eq!(hex(paint::rgb(0, 0, 0)), "#000000");
    }

    #[test]
    fn a_scene_plan_sets_each_colour_once() {
        // The colour dialog costs ~200 ms: the plan groups everything of one colour, so a colour is set once.
        let scene = Scene::parse("sky day; ground grass; house; tree; sun", None).unwrap();
        let img = paint::render_target(&scene.to_svg(320.0, 180.0), 320, 180).unwrap();
        let mut target = Target::quantize(&img, MAX_COLOURS);
        let regions = paint::regions(&mut target, 12);
        let blank = Image::new(320, 180, paint::rgb(255, 255, 255));
        let plan = paint::plan(&target, &regions, &blank, PlanOptions::default(), &[]);
        let colours: Vec<Rgb> = plan.steps.iter().filter_map(|s| if let Step::Colour(c) = s { Some(*c) } else { None }).collect();
        assert!(colours.len() >= 5, "{colours:?}");
        let mut seen = colours.clone();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), colours.len(), "a colour set twice: {colours:?}");
        assert!(paint::similarity(&target, &plan.predicted).score() > 0.9);
    }

    #[test]
    fn apps_without_exact_colours_get_their_palette() {
        let img = Image::new(4, 1, paint::rgb(250, 10, 10));
        let mut t = Target::quantize(&img, 4);
        let swatch = |r, g, b| (Element::default(), (r, g, b));
        restrict(&mut t, &[swatch(0, 0, 0), swatch(237, 28, 36), swatch(255, 255, 255)]);
        assert_eq!(t.palette, vec![paint::rgb(237, 28, 36)]);
    }

    #[test]
    fn lookup_finds_pictures_in_several_languages() {
        let found = lookup("chien, Baum, coche");
        assert!(found.contains("chien: dog"), "{found}");
        assert!(found.contains("Baum: ") && found.contains("tree"), "{found}");
        assert!(found.contains("coche: ") && found.contains("automobile"), "{found}");
        assert!(lookup("zzqx").contains("none; close:"));
        assert!(lookup("").len() > 1000, "the whole list");
    }
}
