//! Pure scene logic: which elements to keep, which fit the budget, and stable ids.

use std::collections::HashMap;

use foxy_core::{Element, Level, Rect};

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
    /// Toggle state: Some(true) on, Some(false) off; None when not a toggle (or mixed).
    pub checked: Option<bool>,
    pub expanded: bool,
    pub selected: bool,
    pub level: Option<Level>,
    /// A heading on a web page (shown with the role "heading").
    pub heading: bool,
    /// Inside a web page (a `document`), as opposed to the app's own chrome (tab strip, toolbar).
    pub in_page: bool,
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

/// A named slider or progress bar with no area: kept as "hidden" because its value can still be read and set
/// (YouTube's volume slider has no size until the mouse is over the mute button).
pub(crate) fn hidden_range(c: &Candidate) -> bool {
    !c.offscreen && c.rect.is_empty() && c.level.is_some() && c.named()
}

/// Whether an element is worth showing at all. `Internal` kinds are dropped by the walker with their subtree.
pub(crate) fn keep(c: &Candidate, window: &Rect) -> bool {
    if hidden_range(c) {
        return true;
    }
    if c.offscreen || c.rect.is_empty() || !c.rect.intersects(window) {
        return false;
    }
    match c.kind() {
        Kind::Interactive => true,
        Kind::Other => c.named(),
        Kind::Internal => false,
    }
}

/// Where an element that is not shown sits: scrolled out of view above (-1) or below (1) the window, or neither
/// (0: hidden for another reason, such as a background browser tab). Only things worth showing count.
pub(crate) fn scrolled_away(c: &Candidate, window: &Rect) -> i8 {
    let worth = c.kind() == Kind::Interactive || c.named();
    if !c.offscreen || c.rect.is_empty() || !worth || c.rect.x >= window.x + window.w || c.rect.x + c.rect.w <= window.x {
        return 0;
    }
    if c.rect.y + c.rect.h <= window.y {
        -1
    } else if c.rect.y >= window.y + window.h {
        1
    } else {
        0
    }
}

/// True when a child only repeats its parent: a text or image inside a link or button with the same name
/// ("Home" link > "Home" text), or a link inside a link with the same name (YouTube nests them). Dropping it
/// saves tokens and the model still sees (and clicks) the parent. Children with a state or level stay.
pub(crate) fn repeats_parent(c: &Candidate, parent_name: &str, parent_role: &str) -> bool {
    let plain = c.kind() == Kind::Other || (c.role == parent_role && c.checked.is_none() && c.level.is_none());
    plain && !parent_name.is_empty() && clean_name(&c.name) == parent_name
}

/// Browser processes whose tab strip is collapsed (lowercase exe names).
const BROWSERS: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "zen.exe", "arc.exe",
    "chromium.exe", "librewolf.exe", "floorp.exe", "waterfox.exe",
];
/// Background tabs listed one by one up to this many; more are folded into one note line.
const MAX_LISTED_TABS: usize = 6;
/// Tab titles named in the note, and their length.
const NOTE_TABS: usize = 12;
const NOTE_TAB_CHARS: usize = 28;

/// True for a web browser's process name (any case).
pub(crate) fn is_browser(process: &str) -> bool {
    BROWSERS.contains(&process.trim().to_lowercase().as_str())
}

/// In a browser with many tabs, the background tabs of the tab strip cost a line each and are rarely needed:
/// removes them from `cands` and returns one note naming them (the selected tab, and tabs inside web pages, stay).
/// None when there are few enough to list.
pub(crate) fn collapse_tabs(cands: &mut Vec<Candidate>) -> Option<String> {
    let strip_tab = |c: &Candidate| c.role == "tabitem" && !c.in_page && !c.selected && !c.focused;
    let count = cands.iter().filter(|c| strip_tab(c)).count();
    if count <= MAX_LISTED_TABS {
        return None;
    }
    let names: Vec<String> = cands
        .iter()
        .filter(|c| strip_tab(c))
        .map(|c| foxy_core::clip(&clean_name(&c.name), NOTE_TAB_CHARS))
        .filter(|n| !n.is_empty())
        .take(NOTE_TABS)
        .collect();
    cands.retain(|c| !strip_tab(c));
    let more = if count > names.len() { " | …" } else { "" };
    Some(format!(
        "{count} other browser tabs not listed: {}{more} (ctrl+tab / ctrl+shift+tab cycle, ctrl+1..8 jump; or \
         focus_window by the tab title)",
        names.join(" | ")
    ))
}

/// Priority tier: lower is more important.
fn tier(c: &Candidate) -> u8 {
    match (c.focused, c.kind(), c.named()) {
        (true, _, _) => 0,
        (_, _, true) if c.heading => 1,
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
        role: if c.heading { "heading".into() } else { c.role.to_string() },
        name,
        value,
        rect: c.rect,
        enabled: c.enabled,
        focused: c.focused,
        password: c.password,
        automation_id: c.automation_id.clone(),
        runtime_id: c.runtime_id.clone(),
        checked: c.checked,
        expanded: c.expanded,
        selected: c.selected,
        level: c.level,
        hidden: hidden_range(c),
        offscreen: false,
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
    fn keeps_named_sliders_without_area_as_hidden() {
        let mut c = cand("slider", Kind::Interactive, "Volume");
        c.rect = Rect::default();
        assert!(!keep(&c, &WINDOW), "no level: nothing to read or set");
        c.level = Some(Level { value: 100.0, min: 0.0, max: 100.0 });
        assert!(keep(&c, &WINDOW));
        assert!(to_element(&c, 1).hidden);
        c.offscreen = true;
        assert!(!keep(&c, &WINDOW), "offscreen ones belong to another tab or scrolled away");
        let mut unnamed = cand("slider", Kind::Interactive, "");
        unnamed.rect = Rect::default();
        unnamed.level = c.level;
        assert!(!keep(&unnamed, &WINDOW));
    }

    #[test]
    fn counts_what_is_scrolled_away() {
        let at = |y: i32, offscreen: bool| {
            let mut c = cand("link", Kind::Interactive, "More");
            c.rect = Rect::new(10, y, 50, 20);
            c.offscreen = offscreen;
            c
        };
        assert_eq!(scrolled_away(&at(-200, true), &WINDOW), -1);
        assert_eq!(scrolled_away(&at(900, true), &WINDOW), 1);
        assert_eq!(scrolled_away(&at(100, true), &WINDOW), 0, "a background tab overlaps the window");
        assert_eq!(scrolled_away(&at(900, false), &WINDOW), 0);
        assert_eq!(scrolled_away(&cand("text", Kind::Other, ""), &WINDOW), 0);
    }

    #[test]
    fn children_repeating_their_parent_are_redundant() {
        assert!(repeats_parent(&cand("text", Kind::Other, "Home"), "Home", "link"));
        assert!(!repeats_parent(&cand("text", Kind::Other, "Home"), "", "link"));
        assert!(repeats_parent(&cand("link", Kind::Interactive, "Home"), "Home", "link"), "link in a link");
        assert!(!repeats_parent(&cand("button", Kind::Interactive, "Wi-Fi"), "Wi-Fi", "listitem"), "other roles stay");
        let mut toggle = cand("button", Kind::Interactive, "Wi-Fi");
        toggle.checked = Some(true);
        assert!(!repeats_parent(&toggle, "Wi-Fi", "button"), "a child with a state stays");
        assert!(!repeats_parent(&cand("text", Kind::Other, "Homes"), "Home", "link"));
    }

    #[test]
    fn headings_are_named_and_preferred() {
        let mut h = cand("text", Kind::Other, "Results");
        h.heading = true;
        assert_eq!(to_element(&h, 1).role, "heading");
        let cands = vec![cand("text", Kind::Other, "a"), h, cand("link", Kind::Interactive, "b")];
        assert_eq!(budget(&cands, 2).0, vec![1, 2]);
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
    fn many_background_browser_tabs_fold_into_one_note() {
        let tab = |name: &str| cand("tabitem", Kind::Interactive, name);
        let mut cands: Vec<Candidate> = (0..9).map(|i| tab(&format!("Page {i}"))).collect();
        cands[3].selected = true;
        let mut in_page = tab("Overview");
        in_page.in_page = true;
        cands.push(in_page);
        cands.push(cand("button", Kind::Interactive, "Reload"));
        let note = collapse_tabs(&mut cands).unwrap();
        assert!(note.starts_with("8 other browser tabs not listed: Page 0 | Page 1 | Page 2 | Page 4"), "{note}");
        let left: Vec<&str> = cands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(left, ["Page 3", "Overview", "Reload"], "the selected tab and page tabs stay");

        let mut few: Vec<Candidate> = (0..6).map(|i| tab(&format!("Tab {i}"))).collect();
        assert!(collapse_tabs(&mut few).is_none());
        assert_eq!(few.len(), 6);
        assert!(is_browser(" MSEdge.exe") && !is_browser("code.exe"));
    }

    #[test]
    fn icon_glyph_names_count_as_unnamed() {
        assert_eq!(clean_name(" \u{EB99} "), "");
        assert_eq!(clean_name("\u{E70F} Edit"), "Edit");
        assert!(!keep(&cand("text", Kind::Other, "\u{EB99}"), &WINDOW));
        assert_eq!(to_element(&cand("button", Kind::Interactive, "\u{E711}Close"), 3).name, "Close");
    }
}
