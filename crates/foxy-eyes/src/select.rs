//! Pure scene logic: which elements to keep, which fit the budget, and stable ids.

use std::collections::HashMap;

use foxy_core::{Element, Rect};

use crate::roles::Kind;

/// Longest value kept per element; the model sees far less, this only bounds memory.
const MAX_VALUE_CHARS: usize = 1000;
/// Ids remembered per window before forgetting the ones not on screen.
const MAX_REMEMBERED_IDS: usize = 4096;

/// One element as read from UI Automation, before filtering.
#[derive(Clone, Debug, Default)]
pub(crate) struct Candidate {
    pub role: &'static str,
    pub kind: Option<Kind>,
    pub name: String,
    pub value: String,
    pub rect: Rect,
    pub enabled: bool,
    pub offscreen: bool,
    pub focused: bool,
    pub password: bool,
    pub automation_id: String,
    pub runtime_id: String,
}

impl Candidate {
    fn kind(&self) -> Kind {
        self.kind.unwrap_or(Kind::Other)
    }

    fn named(&self) -> bool {
        !clean_name(&self.name).is_empty()
    }
}

/// Icon-font glyphs (Unicode private use area) carry no meaning for the model; drop them and trim.
pub(crate) fn clean_name(name: &str) -> String {
    let is_icon = |c: char| ('\u{E000}'..='\u{F8FF}').contains(&c);
    if name.chars().any(is_icon) {
        name.chars().filter(|&c| !is_icon(c)).collect::<String>().trim().to_string()
    } else {
        name.trim().to_string()
    }
}

/// Whether an element is worth showing at all. `Internal` kinds are dropped by the walker with their subtree.
pub(crate) fn keep(c: &Candidate, window: &Rect) -> bool {
    if c.offscreen || c.rect.is_empty() || !c.rect.intersects(window) {
        return false;
    }
    match c.kind() {
        Kind::Interactive => true,
        Kind::Other => c.named(),
        Kind::Internal => false,
    }
}

/// Priority tier: lower is more important.
fn tier(c: &Candidate) -> u8 {
    match (c.focused, c.kind(), c.named()) {
        (true, _, _) => 0,
        (_, Kind::Interactive, true) => 1,
        (_, _, true) => 2,
        _ => 3,
    }
}

/// Picks at most `max` candidates by priority (focused, named interactive, named others, the rest) and returns
/// their indices in the original (reading) order, plus how many were left out.
pub(crate) fn budget(cands: &[Candidate], max: usize) -> (Vec<usize>, usize) {
    if cands.len() <= max {
        return ((0..cands.len()).collect(), 0);
    }
    let mut order: Vec<usize> = (0..cands.len()).collect();
    // Stable sort: within a tier, reading order wins.
    order.sort_by_key(|&i| tier(&cands[i]));
    order.truncate(max);
    order.sort_unstable();
    (order, cands.len() - max)
}

/// Stable short ids per window, keyed by UIA RuntimeId (or a role/name/position fallback).
#[derive(Default)]
pub(crate) struct Ids {
    window: isize,
    map: HashMap<String, u32>,
    next: u32,
}

impl Ids {
    /// Start a new snapshot of `window`; ids reset when the window changes.
    pub fn begin(&mut self, window: isize) {
        if window != self.window || self.next == 0 {
            self.window = window;
            self.map.clear();
            self.next = 1;
        }
    }

    /// The id for this element, assigning a new one if it was never seen.
    pub fn id(&mut self, c: &Candidate) -> u32 {
        let key = if c.runtime_id.is_empty() {
            format!("~{}|{}|{},{}", c.role, c.name, c.rect.x, c.rect.y)
        } else {
            c.runtime_id.clone()
        };
        if let Some(&id) = self.map.get(&key) {
            return id;
        }
        let id = self.next;
        self.next += 1;
        self.map.insert(key, id);
        id
    }

    /// Forget old ids once too many have piled up, keeping the ones in `live`.
    pub fn prune(&mut self, live: &[u32]) {
        if self.map.len() > MAX_REMEMBERED_IDS {
            self.map.retain(|_, id| live.contains(id));
        }
    }
}

/// Turns a kept candidate into the element the model sees. Password values never leave this crate.
pub(crate) fn to_element(c: &Candidate, id: u32) -> Element {
    let name = clean_name(&c.name);
    let value = if c.value.is_empty() || (!c.password && c.value.trim() == name) {
        None
    } else if c.password {
        Some("•••".to_string())
    } else if c.value.chars().count() > MAX_VALUE_CHARS {
        Some(c.value.chars().take(MAX_VALUE_CHARS).collect())
    } else {
        Some(c.value.clone())
    };
    Element {
        id,
        role: c.role.to_string(),
        name,
        value,
        rect: c.rect,
        enabled: c.enabled,
        focused: c.focused,
        password: c.password,
        automation_id: c.automation_id.clone(),
        runtime_id: c.runtime_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(role: &'static str, kind: Kind, name: &str) -> Candidate {
        Candidate {
            role,
            kind: Some(kind),
            name: name.into(),
            rect: Rect::new(10, 10, 50, 20),
            enabled: true,
            ..Default::default()
        }
    }

    const WINDOW: Rect = Rect { x: 0, y: 0, w: 800, h: 600 };

    #[test]
    fn keeps_interactive_even_unnamed() {
        assert!(keep(&cand("button", Kind::Interactive, ""), &WINDOW));
    }

    #[test]
    fn keeps_other_only_when_named() {
        assert!(!keep(&cand("text", Kind::Other, "  "), &WINDOW));
        assert!(keep(&cand("text", Kind::Other, "Hello"), &WINDOW));
    }

    #[test]
    fn drops_offscreen_empty_outside_and_internal() {
        let mut c = cand("button", Kind::Interactive, "OK");
        c.offscreen = true;
        assert!(!keep(&c, &WINDOW));
        let mut c = cand("button", Kind::Interactive, "OK");
        c.rect = Rect::new(5, 5, 0, 10);
        assert!(!keep(&c, &WINDOW));
        let mut c = cand("button", Kind::Interactive, "OK");
        c.rect = Rect::new(900, 10, 20, 20);
        assert!(!keep(&c, &WINDOW));
        assert!(!keep(&cand("scrollbar", Kind::Internal, "Vertical"), &WINDOW));
    }

    #[test]
    fn budget_prefers_focused_then_named_interactive_and_keeps_order() {
        let mut cands = vec![
            cand("text", Kind::Other, "label"),         // tier 2
            cand("button", Kind::Interactive, ""),      // tier 3
            cand("button", Kind::Interactive, "Save"),  // tier 1
            cand("edit", Kind::Interactive, ""),        // focused -> tier 0
            cand("link", Kind::Interactive, "Help"),    // tier 1
        ];
        cands[3].focused = true;
        let (picked, omitted) = budget(&cands, 3);
        assert_eq!(picked, vec![2, 3, 4]);
        assert_eq!(omitted, 2);
        let (all, none) = budget(&cands, 10);
        assert_eq!(all, vec![0, 1, 2, 3, 4]);
        assert_eq!(none, 0);
    }

    #[test]
    fn ids_are_stable_and_reset_per_window() {
        let mut ids = Ids::default();
        let mut a = cand("button", Kind::Interactive, "OK");
        a.runtime_id = "42.1.7".into();
        let b = cand("button", Kind::Interactive, "Cancel");
        ids.begin(100);
        let (ia, ib) = (ids.id(&a), ids.id(&b));
        assert_ne!(ia, ib);
        ids.begin(100);
        assert_eq!(ids.id(&b), ib);
        assert_eq!(ids.id(&a), ia);
        a.name = "Renamed".into(); // same RuntimeId -> same id
        assert_eq!(ids.id(&a), ia);
        ids.begin(200);
        assert_eq!(ids.id(&b), 1);
    }

    #[test]
    fn password_values_are_masked_and_long_values_cut() {
        let mut c = cand("edit", Kind::Interactive, "Password");
        c.password = true;
        c.value = "hunter2".into();
        assert_eq!(to_element(&c, 1).value.as_deref(), Some("•••"));
        c.password = false;
        c.value = "x".repeat(5000);
        assert_eq!(to_element(&c, 1).value.map(|v| v.len()), Some(MAX_VALUE_CHARS));
        c.value.clear();
        assert_eq!(to_element(&c, 1).value, None);
        c.value = "Password".into(); // same as the name: redundant
        assert_eq!(to_element(&c, 1).value, None);
    }

    #[test]
    fn icon_glyph_names_count_as_unnamed() {
        assert_eq!(clean_name(" \u{EB99} "), "");
        assert_eq!(clean_name("\u{E70F} Edit"), "Edit");
        assert!(!keep(&cand("text", Kind::Other, "\u{EB99}"), &WINDOW));
        assert_eq!(to_element(&cand("button", Kind::Interactive, "\u{E711}Close"), 3).name, "Close");
    }
}
