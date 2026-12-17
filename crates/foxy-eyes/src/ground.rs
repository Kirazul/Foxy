//! Grounding: text found only in pixels, merged into the UI Automation table.
//!
//! UI Automation misses what apps draw themselves (canvases, games, remote desktops, some Electron and Java UIs).
//! Windows OCR sees that text. Like UFO²'s hybrid detection, an OCR line is added to the scene only where the tree
//! has nothing: a line that overlaps a listed element by more than 10% (intersection over union), or whose centre
//! falls inside one, is already known. Containers (a pane or document much bigger than the line) don't count, or
//! nothing drawn inside a window would ever be added.

use foxy_core::{Element, Rect, Scene};

use crate::ocr::OcrLine;

/// Role of elements found only in pixels (Windows OCR), not in the UI Automation tree.
pub const OCR_ROLE: &str = "ocrtext";
/// Overlap (intersection over union) above which an OCR line is the same thing as a listed element.
const MAX_OVERLAP: f64 = 0.1;
/// An element more than this many times the line's area is a container, not the line's owner.
const CONTAINER_FACTOR: i64 = 20;
/// Most OCR lines added to one scene.
pub(crate) const MAX_OCR_ELEMENTS: usize = 80;

fn area(r: &Rect) -> i64 {
    r.w.max(0) as i64 * r.h.max(0) as i64
}

/// Intersection over union of two rectangles (0 when they don't overlap).
pub(crate) fn iou(a: &Rect, b: &Rect) -> f64 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let inter = (x1 - x0) as i64 * (y1 - y0) as i64;
    inter as f64 / (area(a) + area(b) - inter) as f64
}

/// Lowercase letters and digits only, to compare an OCR line with an element name.
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// True when a listed element already stands for this OCR line.
fn covered(line: &OcrLine, elements: &[Element]) -> bool {
    let text = norm(&line.text);
    let (cx, cy) = line.rect.center();
    let line_area = area(&line.rect).max(1);
    elements.iter().filter(|e| !e.hidden && !e.rect.is_empty()).any(|e| {
        let same_text = !text.is_empty() && (norm(&e.name) == text || e.value.as_deref().is_some_and(|v| norm(v) == text));
        let small = area(&e.rect) <= CONTAINER_FACTOR * line_area;
        same_text || (small && (iou(&e.rect, &line.rect) > MAX_OVERLAP || e.rect.contains(cx, cy)))
    })
}

/// The OCR lines the scene doesn't have yet, in reading order: real text (two characters or more, with a letter or
/// digit), inside the window, not covered by a listed element. At most [`MAX_OCR_ELEMENTS`].
pub(crate) fn uncovered<'a>(scene: &Scene, lines: &'a [OcrLine]) -> Vec<&'a OcrLine> {
    let window = scene.window_rect;
    lines
        .iter()
        .filter(|l| l.text.trim().chars().count() >= 2 && l.text.chars().any(char::is_alphanumeric))
        .filter(|l| window.is_empty() || window.intersects(&l.rect))
        .filter(|l| !covered(l, &scene.elements))
        .take(MAX_OCR_ELEMENTS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, x: i32, y: i32, w: i32, h: i32) -> OcrLine {
        OcrLine { text: text.into(), rect: Rect::new(x, y, w, h) }
    }

    fn el(role: &str, name: &str, r: Rect) -> Element {
        Element { id: 1, role: role.into(), name: name.into(), rect: r, enabled: true, ..Default::default() }
    }

    #[test]
    fn iou_math() {
        let a = Rect::new(0, 0, 10, 10);
        assert_eq!(iou(&a, &a), 1.0);
        assert_eq!(iou(&a, &Rect::new(20, 20, 5, 5)), 0.0);
        assert!((iou(&a, &Rect::new(5, 0, 10, 10)) - 50.0 / 150.0).abs() < 1e-9);
    }

    #[test]
    fn only_text_the_tree_misses_is_added() {
        let mut s = Scene { window_rect: Rect::new(0, 0, 1000, 800), ..Default::default() };
        s.elements.push(el("pane", "", Rect::new(0, 0, 1000, 800))); // container: doesn't hide anything
        s.elements.push(el("button", "Save", Rect::new(10, 10, 60, 24)));
        s.elements.push(el("text", "Status: ready", Rect::new(500, 700, 200, 20)));
        let lines = vec![
            line("Save", 14, 12, 40, 18),             // inside the button
            line("Score 1200", 300, 300, 120, 24),     // drawn on a canvas: new
            line("Status: ready", 505, 760, 190, 18),  // same text as a listed element, slightly elsewhere
            line("·", 50, 50, 5, 5),                   // noise
            line("Level 3", 300, 340, 80, 24),         // new
            line("Off window", 1200, 10, 80, 20),      // outside the window
        ];
        let added: Vec<&str> = uncovered(&s, &lines).iter().map(|l| l.text.as_str()).collect();
        assert_eq!(added, ["Score 1200", "Level 3"]);
    }

    #[test]
    fn hidden_elements_do_not_cover_text() {
        let mut s = Scene::default();
        s.elements.push(Element { hidden: true, ..el("slider", "Volume", Rect::new(0, 0, 100, 20)) });
        let lines = vec![line("Volume 40", 0, 0, 100, 20)];
        assert_eq!(uncovered(&s, &lines).len(), 1);
    }
}
