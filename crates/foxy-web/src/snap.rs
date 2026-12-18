//! From the browser's own accessibility tree (every frame) and one DOM layout snapshot to the compact list the
//! model reads: what you can act on, landmarks, headings and short text runs, in reading order, each with the
//! page node it stands for and where it is. Pure functions over the DevTools JSON, so they are tested offline.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use foxy_core::Level;
use serde_json::Value;

/// A rectangle in CSS pixels of the top-level viewport: x, y, w, h.
pub type CssRect = [f64; 4];

/// What a node is for the budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Something to act on.
    Control,
    Heading,
    /// A landmark or dialog: where things are.
    Landmark,
    Text,
    Image,
}

/// One line of the page for the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Index of the frame (see [`Frames`]) and the page node, which together say how to reach it.
    pub frame: usize,
    pub backend: i64,
    pub kind: Kind,
    /// Foxy's role names (the same words as on the desktop: button, link, edit, checkbox…).
    pub role: &'static str,
    pub name: String,
    pub value: Option<String>,
    pub rect: Option<CssRect>,
    pub checked: Option<bool>,
    pub expanded: bool,
    pub selected: bool,
    pub focused: bool,
    pub disabled: bool,
    pub password: bool,
    /// A card number, security code or one-time code field: never filled by Foxy.
    pub secret: bool,
    pub required: bool,
    pub level: Option<Level>,
    /// 1-6 for headings.
    pub heading: u8,
}

/// Layout facts about one page node, from the DOM snapshot.
#[derive(Clone, Debug, Default)]
pub struct Dom {
    pub rect: Option<CssRect>,
    pub clickable: bool,
    /// The start of a region with a pointing-hand cursor: a click target made of plain boxes (handlers
    /// delegated to an ancestor, as React apps do).
    pub pointer: bool,
    /// Set for form fields, links and areas only.
    pub tag: String,
    pub input_type: String,
    pub href: String,
    pub autocomplete: String,
}

/// One node of an accessibility tree (the browser's, or one built from the DOM for big pages).
#[derive(Clone, Debug, Default)]
pub struct AxNode {
    pub role: Cow<'static, str>,
    /// Name and value with their white space collapsed.
    pub name: String,
    pub value: String,
    /// Other properties (level, checked, expanded, url…) as the browser gives them.
    pub props: Vec<(Cow<'static, str>, Value)>,
    pub backend: i64,
    pub children: Vec<usize>,
    pub parent: Option<usize>,
    pub ignored: bool,
}

/// One frame's accessibility tree.
pub struct Frame {
    pub frame_id: String,
    pub nodes: Vec<AxNode>,
    pub root: Option<usize>,
}

/// Everything read for one snapshot.
pub struct Frames {
    pub frames: Vec<Frame>,
    /// Layout facts per (frame index, backend node id). The frame index is that of the frame holding the node.
    pub dom: HashMap<(usize, i64), Dom>,
    /// The iframe element (frame index, backend id) that holds each child frame (by frame index).
    pub owners: HashMap<(usize, i64), usize>,
}

impl Frame {
    /// From `Accessibility.getFullAXTree`'s answer.
    pub fn new(frame_id: &str, ax: Value) -> Frame {
        let list = match ax {
            Value::Object(mut m) => match m.remove("nodes") {
                Some(Value::Array(a)) => a,
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let index: HashMap<&str, usize> = list.iter().enumerate().filter_map(|(i, n)| Some((n["nodeId"].as_str()?, i))).collect();
        let mut root = None;
        let mut nodes = Vec::with_capacity(list.len());
        for (i, n) in list.iter().enumerate() {
            let parent = n["parentId"].as_str().and_then(|p| index.get(p).copied());
            if root.is_none() && parent.is_none() && n["nodeId"].is_string() {
                root = Some(i);
            }
            let props = n["properties"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| Some((Cow::Owned(p["name"].as_str()?.to_string()), p["value"]["value"].clone())))
                .collect();
            nodes.push(AxNode {
                role: Cow::Owned(n["role"]["value"].as_str().unwrap_or("").to_string()),
                name: text_of(n, "name"),
                value: text_of(n, "value"),
                props,
                backend: n["backendDOMNodeId"].as_i64().unwrap_or(0),
                children: n["childIds"].as_array().into_iter().flatten().filter_map(|c| c.as_str().and_then(|c| index.get(c).copied())).collect(),
                parent,
                ignored: n["ignored"] == Value::Bool(true),
            });
        }
        Frame { frame_id: frame_id.to_string(), nodes, root }
    }

    /// From a tree built here (see [`crate::dom`]).
    pub fn built(frame_id: &str, nodes: Vec<AxNode>, root: usize) -> Frame {
        Frame { frame_id: frame_id.to_string(), nodes, root: Some(root) }
    }

    /// The document's title and address (its root node's name and url).
    pub fn title_url(&self) -> (String, String) {
        let Some(r) = self.root.and_then(|r| self.nodes.get(r)) else { return (String::new(), String::new()) };
        (r.name.clone(), prop(r, "url").and_then(Value::as_str).unwrap_or("").to_string())
    }
}

/// The documents of one DOM snapshot, with each one's offset in the top viewport and the frame it shows.
/// `origin` is where this snapshot's root document sits in the top viewport (0, 0 for the tab itself; the
/// iframe's content box for an out-of-process frame).
/// One document of a DOM snapshot: (frame id, facts by backend id, child frames: frame id -> owner iframe).
pub type DomDoc = (String, HashMap<i64, Dom>, Vec<(String, i64)>);

pub struct DomDocs {
    /// (frame id, rects and facts by backend id, child frames: frame id -> owner iframe backend id).
    pub docs: Vec<DomDoc>,
}

pub fn index_dom(snapshot: &Value, origin: (f64, f64)) -> DomDocs {
    let strings: Vec<&str> = snapshot["strings"].as_array().into_iter().flatten().map(|s| s.as_str().unwrap_or("")).collect();
    let st = |v: &Value| v.as_i64().and_then(|i| strings.get(i as usize).copied()).unwrap_or("");
    let docs = snapshot["documents"].as_array().cloned().unwrap_or_default();
    // Offsets of each document in the top viewport: the root at `origin`, children inside their iframe.
    let mut offset: Vec<Option<(f64, f64)>> = vec![None; docs.len()];
    // What a child document can show: its iframe's content box (anything outside is clipped away).
    let mut clip: Vec<Option<CssRect>> = vec![None; docs.len()];
    if !docs.is_empty() {
        offset[0] = Some(origin);
    }
    let mut out = Vec::with_capacity(docs.len());
    // Documents come parents first, so one pass sets every child's offset before it is read.
    for (di, doc) in docs.iter().enumerate() {
        let (ox, oy) = offset[di].unwrap_or(origin);
        let sx = doc["scrollOffsetX"].as_f64().unwrap_or(0.0);
        let sy = doc["scrollOffsetY"].as_f64().unwrap_or(0.0);
        let nodes = &doc["nodes"];
        let backend: Vec<i64> = nodes["backendNodeId"].as_array().into_iter().flatten().map(|v| v.as_i64().unwrap_or(0)).collect();
        let names: Vec<&str> = nodes["nodeName"].as_array().into_iter().flatten().map(st).collect();
        let mut facts: HashMap<i64, Dom> = HashMap::with_capacity(backend.len() / 2);
        let clickable: HashSet<i64> = nodes["isClickable"]["index"].as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
        // Attributes, only for the elements whose attributes matter.
        if let Some(attrs) = nodes["attributes"].as_array() {
            for (i, list) in attrs.iter().enumerate() {
                let tag = names.get(i).copied().unwrap_or("");
                if !matches!(tag, "INPUT" | "A" | "TEXTAREA" | "SELECT" | "AREA") {
                    continue;
                }
                let mut d = Dom { tag: tag.to_string(), clickable: clickable.contains(&(i as i64)), ..Default::default() };
                let list: Vec<&Value> = list.as_array().into_iter().flatten().collect();
                for pair in list.chunks(2) {
                    if let [k, v] = pair {
                        match st(k).to_ascii_lowercase().as_str() {
                            "type" => d.input_type = st(v).to_ascii_lowercase(),
                            "href" => d.href = st(v).to_string(),
                            "autocomplete" => d.autocomplete = st(v).to_ascii_lowercase(),
                            _ => {}
                        }
                    }
                }
                facts.insert(backend[i], d);
            }
        }
        for i in clickable.iter().map(|&i| i as usize) {
            if let Some(&b) = backend.get(i) {
                facts.entry(b).or_default().clickable = true;
            }
        }
        let layout = &doc["layout"];
        let rects: HashMap<usize, CssRect> = layout["nodeIndex"]
            .as_array()
            .into_iter()
            .flatten()
            .zip(layout["bounds"].as_array().into_iter().flatten())
            .filter_map(|(n, b)| {
                let b: Vec<f64> = b.as_array()?.iter().filter_map(Value::as_f64).collect();
                (b.len() == 4).then(|| (n.as_u64().unwrap_or(0) as usize, [b[0] - sx + ox, b[1] - sy + oy, b[2], b[3]]))
            })
            .collect();
        let visible = |r: &CssRect| match clip[di] {
            Some(c) => r[0] < c[0] + c[2] && c[0] < r[0] + r[2] && r[1] < c[1] + c[3] && c[1] < r[1] + r[3],
            None => true,
        };
        for (&i, r) in &rects {
            if let Some(&b) = backend.get(i) {
                let shown = visible(r).then_some(*r);
                facts.entry(b).or_default().rect = shown;
            }
        }
        // Pointing-hand regions: an element whose cursor is "pointer" while its parent's is not.
        let cursor: HashMap<usize, &str> = layout["nodeIndex"]
            .as_array()
            .into_iter()
            .flatten()
            .zip(layout["styles"].as_array().into_iter().flatten())
            .filter_map(|(n, st_)| Some((n.as_u64()? as usize, st(st_.get(0)?))))
            .collect();
        let kinds: Vec<i64> = nodes["nodeType"].as_array().into_iter().flatten().map(|v| v.as_i64().unwrap_or(0)).collect();
        let parents: Vec<i64> = nodes["parentIndex"].as_array().into_iter().flatten().map(|v| v.as_i64().unwrap_or(-1)).collect();
        for (&i, &c) in &cursor {
            if c == "pointer" && kinds.get(i) == Some(&1) {
                let parent = parents.get(i).copied().unwrap_or(-1);
                let inherited = parent >= 0 && cursor.get(&(parent as usize)) == Some(&"pointer");
                if !inherited && let Some(&b) = backend.get(i) {
                    facts.entry(b).or_default().pointer = true;
                }
            }
        }
        let mut children = Vec::new();
        let cdi = &nodes["contentDocumentIndex"];
        for (n, d) in cdi["index"].as_array().into_iter().flatten().zip(cdi["value"].as_array().into_iter().flatten()) {
            let (Some(n), Some(d)) = (n.as_u64(), d.as_u64()) else { continue };
            let (n, d) = (n as usize, d as usize);
            if let (Some(r), true) = (rects.get(&n), d < offset.len()) {
                // The content box: the iframe's border is split evenly around the child document's viewport.
                let (cw, ch) = docs.get(d).map(viewport_size).unwrap_or((r[2], r[3]));
                let (x, y) = (r[0] + ((r[2] - cw) / 2.0).max(0.0), r[1] + ((r[3] - ch) / 2.0).max(0.0));
                offset[d] = Some((x, y));
                clip[d] = Some([x, y, cw, ch]);
            }
            if let (Some(child), Some(&b)) = (docs.get(d), backend.get(n)) {
                children.push((st(&child["frameId"]).to_string(), b));
            }
        }
        out.push((st(&doc["frameId"]).to_string(), facts, children));
    }
    DomDocs { docs: out }
}

/// A document's viewport size: its #document node's layout box.
fn viewport_size(doc: &Value) -> (f64, f64) {
    let b = &doc["layout"]["bounds"][0];
    (b[2].as_f64().unwrap_or(0.0), b[3].as_f64().unwrap_or(0.0))
}

/// Roles for things you act on: (AX role, Foxy role).
const CONTROLS: &[(&str, &str)] = &[
    ("button", "button"),
    ("link", "link"),
    ("textbox", "edit"),
    // Date and time fields: one field (their day / month / year parts are the browser's own).
    ("date", "edit"),
    ("Date", "edit"),
    ("DateTime", "edit"),
    ("InputTime", "edit"),
    ("time", "edit"),
    ("searchbox", "edit"),
    ("combobox", "combobox"),
    ("listbox", "list"),
    ("option", "listitem"),
    ("checkbox", "checkbox"),
    ("switch", "checkbox"),
    ("radio", "radio"),
    ("slider", "slider"),
    ("spinbutton", "spinner"),
    ("tab", "tabitem"),
    ("menuitem", "menuitem"),
    ("menuitemcheckbox", "menuitem"),
    ("menuitemradio", "menuitem"),
    ("treeitem", "treeitem"),
    ("PopUpButton", "button"),
    ("ToggleButton", "button"),
    ("DisclosureTriangle", "button"),
    ("MenuListPopup", "list"),
    ("columnheader", "headeritem"),
    ("scrollbar", "slider"),
    ("video", "media"),
    ("audio", "media"),
];

const LANDMARKS: &[(&str, &str)] = &[
    ("dialog", "dialog"),
    ("alertdialog", "dialog"),
    ("alert", "alert"),
    ("navigation", "navigation"),
    ("main", "main"),
    ("search", "search"),
    ("form", "form"),
    ("banner", "banner"),
    ("contentinfo", "footer"),
    ("complementary", "aside"),
    ("region", "region"),
    ("table", "table"),
    ("grid", "table"),
    ("toolbar", "toolbar"),
    ("menu", "menu"),
    ("menubar", "menu"),
    ("tablist", "tabs"),
    ("status", "status"),
];

/// Text containers whose words are read as one run.
const BLOCKS: &[&str] = &[
    "paragraph", "listitem", "cell", "gridcell", "rowheader", "blockquote", "caption", "term", "definition", "figure",
    "LabelText", "Legend", "article", "note", "Pre", "code", "generic", "group", "list", "row", "section",
];

fn prop<'a>(n: &'a AxNode, name: &str) -> Option<&'a Value> {
    n.props.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn truthy(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true))) || v.and_then(Value::as_str) == Some("true")
}

fn text_of(n: &Value, key: &str) -> String {
    let v = &n[key]["value"];
    match v {
        Value::String(s) => s.split_whitespace().collect::<Vec<_>>().join(" "),
        Value::Number(x) => x.to_string(),
        _ => String::new(),
    }
}

struct Walk<'a> {
    f: &'a Frames,
    out: Vec<Node>,
    /// A run of text being gathered: (frame, first text node, text, rect).
    run: Option<(usize, i64, String, Option<CssRect>)>,
    seen_frames: HashSet<usize>,
}

fn union(a: Option<CssRect>, b: Option<CssRect>) -> Option<CssRect> {
    match (a, b) {
        (Some(a), Some(b)) if b[2] > 0.0 && b[3] > 0.0 => {
            if a[2] <= 0.0 || a[3] <= 0.0 {
                return Some(b);
            }
            let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
            let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
            Some([x0, y0, x1 - x0, y1 - y0])
        }
        (a, None) => a,
        (None, b) => b,
        (a, _) => a,
    }
}

impl Walk<'_> {
    fn flush(&mut self) {
        if let Some((frame, backend, text, rect)) = self.run.take() {
            let text = text.trim().to_string();
            // A lone comma or bullet between two links says nothing.
            if text.chars().filter(|c| c.is_alphanumeric()).count() >= 2 {
                self.out.push(Node { frame, backend, kind: Kind::Text, role: "text", name: text, rect, ..blank() });
            }
        }
    }

    fn add_text(&mut self, frame: usize, backend: i64, text: &str) {
        let rect = self.f.dom.get(&(frame, backend)).and_then(|d| d.rect);
        match &mut self.run {
            Some((f, _, t, r)) if *f == frame => {
                if !t.ends_with(' ') && !text.starts_with([',', '.', ';', ':', ')', '!', '?']) {
                    t.push(' ');
                }
                t.push_str(text);
                *r = union(*r, rect);
            }
            _ => {
                self.flush();
                self.run = Some((frame, backend, text.to_string(), rect));
            }
        }
    }

    /// `quiet`: inside something already named for the model (a control or heading): its text is not repeated.
    fn node(&mut self, frame: usize, id: usize, quiet: bool, parent_name: &str, depth: usize) {
        if depth > 400 {
            return;
        }
        let f = self.f;
        let Some(n) = f.frames[frame].nodes.get(id) else { return };
        let ignored = n.ignored;
        let role: &str = &n.role;
        let backend = n.backend;
        let walk_children = |w: &mut Self, quiet: bool, name: &str| {
            for &c in &n.children {
                w.node(frame, c, quiet, name, depth + 1);
            }
        };
        if ignored || role == "none" || role == "InlineTextBox" {
            walk_children(self, quiet, parent_name);
            return;
        }
        let name = dedupe(n.name.clone());
        let dom = self.f.dom.get(&(frame, backend));
        let rect = dom.and_then(|d| d.rect);
        if role == "Iframe" {
            self.flush();
            if let Some(&child) = self.f.owners.get(&(frame, backend))
                && self.seen_frames.insert(child)
                && let Some(root) = self.f.frames[child].root
            {
                self.node(child, root, false, "", depth + 1);
            }
            return;
        }
        if role == "StaticText" {
            if !quiet && !name.is_empty() {
                self.add_text(frame, backend, &name);
            }
            return;
        }
        if role == "RootWebArea" {
            walk_children(self, false, "");
            self.flush();
            return;
        }
        if role == "MenuListPopup" && !parent_expanded(n, &self.f.frames[frame]) {
            // The options of a closed <select>: set_value lists them when needed.
            return;
        }
        let mut name = name;
        let control = CONTROLS.iter().find(|(r, _)| *r == role).map(|(_, f)| *f).or_else(|| {
            // Something you click that the page didn't mark as a control: a click handler, or a pointing-hand
            // region (div "buttons" of apps that delegate their handlers).
            let clicky = dom.is_some_and(|d| d.clickable || d.pointer)
                && matches!(role, "generic" | "image" | "img" | "listitem" | "cell" | "gridcell" | "row" | "paragraph");
            if !clicky || quiet {
                return None;
            }
            if name.is_empty() {
                // A whole region with one delegated handler (an app's root) is not one button.
                name = subtree_text(&self.f.frames[frame], n, 81);
            }
            (!name.is_empty() && name.chars().count() <= 80).then_some("button")
        });
        if let Some(frole) = control {
            self.flush();
            let mut node = Node { frame, backend, kind: Kind::Control, role: frole, name: name.clone(), rect, ..blank() };
            fill_states(&mut node, n, dom);
            // A repeat of its parent control (a link inside a same-named link) adds nothing.
            if !(quiet && !parent_name.is_empty() && name == parent_name && node.checked.is_none()) {
                self.out.push(node);
            }
            if !matches!(role, "date" | "Date" | "DateTime" | "InputTime" | "time") && !(frole == "edit" && dom.is_some_and(|d| is_datetime(&d.input_type))) {
                walk_children(self, true, &name);
            }
            self.flush();
            return;
        }
        if role == "heading" {
            self.flush();
            let level = prop(n, "level").and_then(Value::as_u64).unwrap_or(2).clamp(1, 6) as u8;
            if !name.is_empty() {
                self.out.push(Node { frame, backend, kind: Kind::Heading, role: "heading", name: name.clone(), rect, heading: level, ..blank() });
            }
            walk_children(self, true, &name);
            return;
        }
        if let Some(&(_, frole)) = LANDMARKS.iter().find(|(r, _)| *r == role) {
            self.flush();
            // Landmarks without a name only when they say something on their own (a dialog, the main part).
            if !name.is_empty() || matches!(frole, "dialog" | "alert" | "main" | "search") {
                let mut node = Node { frame, backend, kind: Kind::Landmark, role: frole, name: name.clone(), rect, ..blank() };
                fill_states(&mut node, n, dom);
                self.out.push(node);
            }
            walk_children(self, quiet, parent_name);
            self.flush();
            return;
        }
        if matches!(role, "image" | "img") && !quiet && !name.is_empty() {
            self.flush();
            self.out.push(Node { frame, backend, kind: Kind::Image, role: "image", name, rect, ..blank() });
            return;
        }
        let block = BLOCKS.contains(&role) || role == "LineBreak";
        if block {
            self.flush();
        }
        walk_children(self, quiet, parent_name);
        if block {
            self.flush();
        }
    }
}

fn is_datetime(input_type: &str) -> bool {
    matches!(input_type, "date" | "time" | "datetime-local" | "month" | "week")
}

/// Is the parent of this node (a <select>'s popup) open?
fn parent_expanded(n: &AxNode, frame: &Frame) -> bool {
    n.parent.and_then(|p| frame.nodes.get(p)).is_some_and(|p| truthy(prop(p, "expanded")))
}

/// The words under a node (for click targets the page left unnamed), at most `max` characters.
fn subtree_text(frame: &Frame, n: &AxNode, max: usize) -> String {
    let mut out = String::new();
    let mut stack: Vec<&AxNode> = vec![n];
    let mut seen = 0;
    while let Some(x) = stack.pop() {
        seen += 1;
        if seen > 200 || out.chars().count() > max {
            break;
        }
        if x.role == "StaticText" {
            if !x.name.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&x.name);
            }
            continue;
        }
        stack.extend(x.children.iter().rev().filter_map(|&c| frame.nodes.get(c)));
    }
    out.chars().take(max).collect::<String>().trim().to_string()
}

/// "Jour Jour" -> "Jour": a name the browser built twice from the same label.
fn dedupe(name: String) -> String {
    let words: Vec<&str> = name.split(' ').collect();
    let half = words.len() / 2;
    if words.len() >= 2 && words.len().is_multiple_of(2) && words[..half] == words[half..] { words[..half].join(" ") } else { name }
}

fn blank() -> Node {
    Node {
        frame: 0,
        backend: 0,
        kind: Kind::Text,
        role: "text",
        name: String::new(),
        value: None,
        rect: None,
        checked: None,
        expanded: false,
        selected: false,
        focused: false,
        disabled: false,
        password: false,
        secret: false,
        required: false,
        level: None,
        heading: 0,
    }
}

fn fill_states(node: &mut Node, n: &AxNode, dom: Option<&Dom>) {
    let value = n.value.clone();
    node.focused = truthy(prop(n, "focused"));
    node.disabled = truthy(prop(n, "disabled"));
    node.required = truthy(prop(n, "required"));
    node.expanded = truthy(prop(n, "expanded"));
    node.selected = truthy(prop(n, "selected"));
    node.checked = match prop(n, "checked").or_else(|| prop(n, "pressed")).and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_bool().map(|b| b.to_string()))) {
        Some(s) if s == "true" => Some(true),
        Some(s) if s == "false" => Some(false),
        _ => None,
    };
    if let (Some(v), Some(min), Some(max)) = (
        prop(n, "valuenow").and_then(Value::as_f64).or_else(|| value.parse().ok()),
        prop(n, "valuemin").and_then(Value::as_f64),
        prop(n, "valuemax").and_then(Value::as_f64),
    ) && max > min
    {
        node.level = Some(Level { value: v, min, max });
    }
    if let Some(d) = dom {
        node.password = d.input_type == "password";
        node.secret = d.autocomplete.starts_with("cc-") || d.autocomplete.contains(" cc-") || d.autocomplete == "one-time-code";
        if node.role == "link" && !d.href.is_empty() && value.is_empty() {
            node.value = Some(d.href.clone());
            return;
        }
    }
    if node.role == "link"
        && let Some(url) = prop(n, "url").and_then(Value::as_str)
    {
        node.value = Some(url.to_string());
        return;
    }
    if !value.is_empty() && node.level.is_none() {
        // Never pass on what a password field holds.
        node.value = Some(if node.password { "•••".into() } else { value });
    }
}

/// The page's lines in reading order.
pub fn nodes(f: &Frames) -> Vec<Node> {
    let mut w = Walk { f, out: Vec::new(), run: None, seen_frames: HashSet::from([0]) };
    if let Some(root) = f.frames.first().and_then(|fr| fr.root) {
        w.node(0, root, false, "", 0);
    }
    w.flush();
    // A label's text right before or after its own field says nothing new.
    let out = w.out;
    let keep: Vec<bool> = (0..out.len())
        .map(|i| {
            let n = &out[i];
            let near = |j: Option<usize>| j.and_then(|j| out.get(j)).is_some_and(|o| o.kind == Kind::Control && o.frame == n.frame && o.name.starts_with(n.name.trim_end_matches([' ', '*', ':'])));
            let same = |j: Option<usize>| j.and_then(|j| out.get(j)).is_some_and(|o| o.kind == Kind::Heading && o.name == n.name);
            match n.kind {
                Kind::Text => !(near(i.checked_sub(1)) || near(Some(i + 1))),
                // A product photo named like the product's heading next to it.
                Kind::Image => !(same(i.checked_sub(1)) || same(Some(i + 1))),
                _ => true,
            }
        })
        .collect();
    out.into_iter().zip(keep).filter(|(_, k)| *k).map(|(n, _)| n).collect()
}

/// Where a node is relative to the viewport (`view`: width, height): -1 above, 0 in view, 1 below (also left or
/// right of it), 2 without a box.
pub fn place(rect: Option<CssRect>, view: (f64, f64)) -> i8 {
    match rect {
        None => 2,
        Some(r) if r[2] <= 0.0 && r[3] <= 0.0 => 2,
        Some(r) if r[1] + r[3] <= 0.0 => -1,
        Some(r) if r[1] >= view.1 || r[0] >= view.0 || r[0] + r[2] <= 0.0 => 1,
        Some(_) => 0,
    }
}

/// Picks what fits in `budget` lines: everything in view first (text last), then controls and headings out of
/// view, nearest first. Returns the kept indexes in reading order and the counts left out above and below.
pub fn budget(nodes: &[Node], view: (f64, f64), budget: usize) -> (Vec<usize>, usize, usize) {
    let mut ranked: Vec<(u8, f64, usize)> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let p = place(n.rect, view);
        let distance = match (p, n.rect) {
            (-1, Some(r)) => -(r[1] + r[3]),
            (1, Some(r)) => (r[1] - view.1).max(0.0),
            _ => 0.0,
        };
        let tier = match (p, n.kind) {
            (0, Kind::Control | Kind::Heading | Kind::Landmark) => 0,
            (0, _) => 1,
            // Controls without a box (hidden inputs behind custom widgets) and out of view: still actionable.
            (_, Kind::Control) => 2,
            (_, Kind::Heading) => 3,
            _ => 9,
        };
        if tier < 9 {
            ranked.push((tier, distance, i));
        }
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut keep: Vec<usize> = ranked.iter().take(budget).map(|r| r.2).collect();
    keep.sort_unstable();
    let kept: HashSet<usize> = keep.iter().copied().collect();
    let (mut above, mut below) = (0, 0);
    for (i, n) in nodes.iter().enumerate() {
        if kept.contains(&i) || n.kind == Kind::Landmark {
            continue;
        }
        match place(n.rect, view) {
            -1 => above += 1,
            1 => below += 1,
            _ => {}
        }
    }
    (keep, above, below)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ax(nodes: Value) -> Value {
        json!({ "nodes": nodes })
    }

    fn sample() -> Frames {
        let main = Frame::new(
            "F1",
            ax(json!([
                { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Shop" }, "childIds": ["2", "9"], "backendDOMNodeId": 1 },
                { "nodeId": "2", "ignored": true, "role": { "value": "none" }, "childIds": ["3", "4", "5", "7", "8"], "parentId": "1", "backendDOMNodeId": 2 },
                { "nodeId": "3", "role": { "value": "heading" }, "name": { "value": "Fox plush" }, "properties": [{ "name": "level", "value": { "value": 2 } }], "childIds": ["31"], "parentId": "2", "backendDOMNodeId": 3 },
                { "nodeId": "31", "role": { "value": "StaticText" }, "name": { "value": "Fox plush" }, "parentId": "3", "backendDOMNodeId": 31 },
                { "nodeId": "4", "role": { "value": "paragraph" }, "childIds": ["41", "42", "43"], "parentId": "2", "backendDOMNodeId": 4 },
                { "nodeId": "41", "role": { "value": "StaticText" }, "name": { "value": "Read our" }, "parentId": "4", "backendDOMNodeId": 41 },
                { "nodeId": "42", "role": { "value": "link" }, "name": { "value": "terms" }, "childIds": ["421"], "parentId": "4", "backendDOMNodeId": 42 },
                { "nodeId": "421", "role": { "value": "StaticText" }, "name": { "value": "terms" }, "parentId": "42", "backendDOMNodeId": 421 },
                { "nodeId": "43", "role": { "value": "StaticText" }, "name": { "value": "." }, "parentId": "4", "backendDOMNodeId": 43 },
                { "nodeId": "5", "role": { "value": "textbox" }, "name": { "value": "Password" }, "value": { "value": "hunter2" }, "properties": [{ "name": "focused", "value": { "value": true } }], "parentId": "2", "backendDOMNodeId": 5 },
                { "nodeId": "7", "role": { "value": "checkbox" }, "name": { "value": "Gift wrap" }, "properties": [{ "name": "checked", "value": { "value": "true" } }], "parentId": "2", "backendDOMNodeId": 7 },
                { "nodeId": "8", "role": { "value": "Iframe" }, "name": { "value": "Ad" }, "parentId": "2", "backendDOMNodeId": 8 },
                { "nodeId": "9", "role": { "value": "generic" }, "name": { "value": "Add to cart" }, "parentId": "1", "backendDOMNodeId": 9 },
            ])),
        );
        let child = Frame::new(
            "F2",
            ax(json!([
                { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Ad" }, "childIds": ["2"], "backendDOMNodeId": 1 },
                { "nodeId": "2", "role": { "value": "button" }, "name": { "value": "Close ad" }, "parentId": "1", "backendDOMNodeId": 2 },
            ])),
        );
        let mut dom = HashMap::new();
        dom.insert((0, 5), Dom { input_type: "password".into(), tag: "INPUT".into(), rect: Some([0.0, 10.0, 100.0, 20.0]), ..Default::default() });
        dom.insert((0, 9), Dom { clickable: true, rect: Some([0.0, 2000.0, 80.0, 20.0]), ..Default::default() });
        dom.insert((0, 42), Dom { tag: "A".into(), href: "https://example.com/terms".into(), ..Default::default() });
        let mut owners = HashMap::new();
        owners.insert((0, 8), 1);
        Frames { frames: vec![main, child], dom, owners }
    }

    #[test]
    fn reads_the_page_in_order_with_frames_and_states() {
        let n = nodes(&sample());
        let lines: Vec<String> = n.iter().map(|n| format!("{} {} {:?}", n.role, n.name, n.value)).collect();
        assert_eq!(
            lines,
            [
                "heading Fox plush None",
                "text Read our None",
                "link terms Some(\"https://example.com/terms\")",
                "edit Password Some(\"•••\")",
                "checkbox Gift wrap None",
                "button Close ad None",
                "button Add to cart None",
            ]
        );
        assert_eq!(n[0].heading, 2);
        assert!(n[3].password && n[3].focused, "never the password itself");
        assert_eq!(n[4].checked, Some(true));
        assert_eq!(n[5].frame, 1, "the iframe's button comes from the child frame, in place");
    }

    #[test]
    fn the_budget_keeps_what_is_in_view_then_nearest_controls() {
        let mk = |kind: Kind, y: f64| Node { kind, rect: Some([0.0, y, 10.0, 10.0]), ..blank() };
        let nodes = vec![mk(Kind::Text, -500.0), mk(Kind::Control, 10.0), mk(Kind::Text, 20.0), mk(Kind::Control, 5000.0), mk(Kind::Control, 1200.0), mk(Kind::Text, 3000.0)];
        let (keep, above, below) = budget(&nodes, (800.0, 1000.0), 3);
        assert_eq!(keep, vec![1, 2, 4]);
        assert_eq!((above, below), (1, 2));
    }

    #[test]
    fn child_documents_sit_inside_their_iframe() {
        let snap = json!({
            "strings": ["F1", "#document", "IFRAME", "F2", "BUTTON"],
            "documents": [
                { "frameId": 0, "scrollOffsetX": 0, "scrollOffsetY": 100,
                  "nodes": { "backendNodeId": [1, 2], "nodeName": [1, 2], "contentDocumentIndex": { "index": [1], "value": [1] } },
                  "layout": { "nodeIndex": [0, 1], "bounds": [[0, 0, 800, 600], [50, 300, 304, 204]] } },
                { "frameId": 3, "scrollOffsetX": 0, "scrollOffsetY": 0,
                  "nodes": { "backendNodeId": [10, 11], "nodeName": [1, 4] },
                  "layout": { "nodeIndex": [0, 1], "bounds": [[0, 0, 300, 200], [10, 10, 40, 20]] } }
            ]
        });
        let d = index_dom(&snap, (0.0, 0.0));
        assert_eq!(d.docs[0].2, vec![("F2".to_string(), 2)]);
        assert_eq!(d.docs[0].1[&2].rect, Some([50.0, 200.0, 304.0, 204.0]), "scrolled by 100");
        assert_eq!(d.docs[1].1[&11].rect, Some([62.0, 212.0, 40.0, 20.0]), "inside the iframe's border");
    }
}
