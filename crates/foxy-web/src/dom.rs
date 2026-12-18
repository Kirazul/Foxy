//! Big pages: the browser's full accessibility tree of a 40 000-node page is ~10 MB and half a second to build,
//! most of it for text far out of view. For those, the same page outline is built here from the DOM snapshot
//! alone (read anyway, ~5x smaller and faster): roles from tags and ARIA attributes, names from labels, alt,
//! aria-label(ledby), title and contents, states from the form values the snapshot carries. The result has the
//! shape of `Accessibility.getFullAXTree`, so the one walk in `snap` reads both.

use std::collections::HashMap;

use std::borrow::Cow;

use serde_json::{Value, json};

use crate::snap::{AxNode, Frame};

/// Pages with more DOM nodes than this (all frames of the tab) are read from the DOM snapshot only.
pub const BIG: usize = 6000;

/// Number of nodes in a DOM snapshot.
pub fn size(snapshot: &Value) -> usize {
    snapshot["documents"].as_array().into_iter().flatten().map(|d| d["nodes"]["parentIndex"].as_array().map_or(0, Vec::len)).sum()
}

struct Doc<'a> {
    st: &'a [&'a str],
    parent: Vec<i64>,
    kind: Vec<i64>,
    name: Vec<usize>,
    backend: Vec<i64>,
    attrs: Vec<Vec<(usize, usize)>>,
    children: Vec<Vec<usize>>,
    /// Rendered text of text nodes (layout text), by node.
    text: HashMap<usize, usize>,
    laid_out: Vec<bool>,
    input_value: HashMap<usize, usize>,
    checked: Vec<bool>,
    selected: Vec<bool>,
    frame_doc: HashMap<usize, usize>,
    shadow: HashMap<usize, usize>,
    by_id: HashMap<&'a str, usize>,
    label_for: HashMap<&'a str, usize>,
}

fn rare_bool(v: &Value, n: usize) -> Vec<bool> {
    let mut out = vec![false; n];
    for i in v["index"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
        if let Some(x) = out.get_mut(i as usize) {
            *x = true;
        }
    }
    out
}

fn rare_map(v: &Value) -> HashMap<usize, usize> {
    v["index"].as_array().into_iter().flatten().zip(v["value"].as_array().into_iter().flatten()).filter_map(|(i, x)| Some((i.as_u64()? as usize, x.as_u64()? as usize))).collect()
}

fn ints(v: &Value) -> Vec<i64> {
    v.as_array().into_iter().flatten().map(|x| x.as_i64().unwrap_or(-1)).collect()
}

impl<'a> Doc<'a> {
    fn new(doc: &Value, st: &'a [&'a str]) -> Doc<'a> {
        let nodes = &doc["nodes"];
        let parent = ints(&nodes["parentIndex"]);
        let n = parent.len();
        let mut children = vec![Vec::new(); n];
        for (i, &p) in parent.iter().enumerate() {
            if p >= 0 && (p as usize) < n {
                children[p as usize].push(i);
            }
        }
        let attrs: Vec<Vec<(usize, usize)>> = nodes["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                // An empty value comes as -1: kept (as no string), or every pair after it would shift.
                let v: Vec<usize> = a.as_array().into_iter().flatten().map(|x| x.as_u64().map_or(usize::MAX, |x| x as usize)).collect();
                v.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect()
            })
            .collect();
        let layout = &doc["layout"];
        let mut laid_out = vec![false; n];
        let mut text = HashMap::new();
        let styles = layout["styles"].as_array();
        for (li, ni) in layout["nodeIndex"].as_array().into_iter().flatten().enumerate() {
            let Some(ni) = ni.as_u64().map(|x| x as usize) else { continue };
            // Boxes with visibility: hidden are laid out but not seen (closed menus, off-canvas panels).
            let hidden = styles.and_then(|s| s.get(li)).and_then(|s| s.get(1)).and_then(Value::as_u64).and_then(|v| st.get(v as usize)).is_some_and(|v| *v == "hidden" || *v == "collapse");
            if hidden {
                continue;
            }
            if let Some(x) = laid_out.get_mut(ni) {
                *x = true;
            }
            if let Some(t) = layout["text"][li].as_i64().filter(|&t| t >= 0) {
                text.insert(ni, t as usize);
            }
        }
        let mut d = Doc {
            st,
            parent,
            kind: ints(&nodes["nodeType"]),
            name: ints(&nodes["nodeName"]).into_iter().map(|x| x.max(0) as usize).collect(),
            backend: ints(&nodes["backendNodeId"]),
            attrs,
            children,
            text,
            laid_out,
            input_value: rare_map(&nodes["inputValue"]),
            checked: rare_bool(&nodes["inputChecked"], n),
            selected: rare_bool(&nodes["optionSelected"], n),
            frame_doc: rare_map(&nodes["contentDocumentIndex"]),
            shadow: HashMap::new(),
            by_id: HashMap::new(),
            label_for: HashMap::new(),
        };
        // shadowRootType is rare string data: which shadow roots are the browser's own (input internals).
        let sr = &nodes["shadowRootType"];
        for (i, v) in sr["index"].as_array().into_iter().flatten().zip(sr["value"].as_array().into_iter().flatten()) {
            if let (Some(i), Some(v)) = (i.as_u64(), v.as_u64()) {
                d.shadow.insert(i as usize, v as usize);
            }
        }
        for i in 0..n {
            if let Some(id) = d.attr(i, "id") {
                d.by_id.entry(id).or_insert(i);
            }
            if d.tag(i) == "LABEL"
                && let Some(f) = d.attr(i, "for")
            {
                d.label_for.entry(f).or_insert(i);
            }
        }
        d
    }

    fn s(&self, i: usize) -> &'a str {
        self.st.get(i).copied().unwrap_or("")
    }

    fn tag(&self, i: usize) -> &'a str {
        self.name.get(i).map_or("", |&x| self.s(x))
    }

    fn attr(&self, i: usize, key: &str) -> Option<&'a str> {
        self.attrs.get(i)?.iter().find(|(k, _)| self.s(*k).eq_ignore_ascii_case(key)).map(|(_, v)| self.s(*v))
    }

    /// The rendered words under a node, at most `max` characters (None: hidden).
    fn words(&self, i: usize, max: usize, out: &mut String) {
        if out.len() > max {
            return;
        }
        match self.kind.get(i) {
            Some(3) => {
                if let Some(&t) = self.text.get(&i).filter(|_| self.laid_out[i]) {
                    push_words(out, self.s(t));
                }
            }
            Some(1) => {
                if self.attr(i, "aria-hidden") == Some("true") || matches!(self.tag(i), "SCRIPT" | "STYLE" | "NOSCRIPT" | "TEMPLATE") {
                    return;
                }
                if self.tag(i) == "IMG" {
                    if let Some(a) = self.attr(i, "alt") {
                        push_words(out, a);
                    }
                    return;
                }
                for &c in &self.children[i] {
                    self.words(c, max, out);
                }
            }
            _ => {
                for &c in &self.children[i] {
                    self.words(c, max, out);
                }
            }
        }
    }

    fn content(&self, i: usize) -> String {
        let mut s = String::new();
        self.words(i, 200, &mut s);
        s.chars().take(200).collect()
    }

    fn labelled_by(&self, i: usize) -> Option<String> {
        let ids = self.attr(i, "aria-labelledby")?;
        let mut s = String::new();
        for id in ids.split_whitespace() {
            if let Some(&n) = self.by_id.get(id) {
                self.words(n, 200, &mut s);
            }
        }
        (!s.is_empty()).then_some(s)
    }
}

fn push_words(out: &mut String, t: &str) {
    for w in t.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
}

/// (role, implicit) for an element: the ARIA role if given, else the tag's.
fn role_of(d: &Doc, i: usize, tag: &str) -> &'static str {
    if let Some(r) = d.attr(i, "role").and_then(|r| r.split_whitespace().next()) {
        return match r.to_ascii_lowercase().as_str() {
            "button" => "button",
            "link" => "link",
            "textbox" => "textbox",
            "searchbox" => "searchbox",
            "combobox" => "combobox",
            "listbox" => "listbox",
            "option" => "option",
            "checkbox" => "checkbox",
            "switch" => "switch",
            "radio" => "radio",
            "slider" => "slider",
            "spinbutton" => "spinbutton",
            "tab" => "tab",
            "tablist" => "tablist",
            "menuitem" => "menuitem",
            "menuitemcheckbox" => "menuitemcheckbox",
            "menuitemradio" => "menuitemradio",
            "menu" => "menu",
            "menubar" => "menubar",
            "treeitem" => "treeitem",
            "dialog" => "dialog",
            "alertdialog" => "alertdialog",
            "alert" => "alert",
            "navigation" => "navigation",
            "main" => "main",
            "search" => "search",
            "banner" => "banner",
            "contentinfo" => "contentinfo",
            "complementary" => "complementary",
            "region" => "region",
            "toolbar" => "toolbar",
            "status" => "status",
            "heading" => "heading",
            "img" | "image" => "image",
            "presentation" | "none" => "none",
            "columnheader" => "columnheader",
            "grid" | "table" | "treegrid" => "table",
            _ => "generic",
        };
    }
    match tag {
        "A" if d.attr(i, "href").is_some() => "link",
        "BUTTON" | "SUMMARY" => "button",
        "INPUT" => match d.attr(i, "type").unwrap_or("text").to_ascii_lowercase().as_str() {
            "hidden" => "none",
            "checkbox" => "checkbox",
            "radio" => "radio",
            "range" => "slider",
            "number" => "spinbutton",
            "submit" | "button" | "reset" | "image" => "button",
            "search" => "searchbox",
            "file" => "button",
            _ => "textbox",
        },
        "TEXTAREA" => "textbox",
        "SELECT" if d.attr(i, "multiple").is_some() || d.attr(i, "size").and_then(|s| s.parse::<u32>().ok()).unwrap_or(1) > 1 => "listbox",
        "SELECT" => "combobox",
        "OPTION" => "option",
        "H1" | "H2" | "H3" | "H4" | "H5" | "H6" => "heading",
        "NAV" => "navigation",
        "MAIN" => "main",
        "HEADER" => "banner",
        "FOOTER" => "contentinfo",
        "ASIDE" => "complementary",
        "FORM" => "form",
        "DIALOG" => "dialog",
        "TABLE" => "table",
        "TH" => "columnheader",
        "TD" => "cell",
        "TR" => "row",
        "LI" => "listitem",
        "UL" | "OL" => "list",
        "P" => "paragraph",
        "LABEL" => "LabelText",
        "IMG" => "image",
        "IFRAME" | "FRAME" => "Iframe",
        "VIDEO" => "video",
        "AUDIO" => "audio",
        "PRE" => "Pre",
        "BLOCKQUOTE" => "blockquote",
        "BR" => "LineBreak",
        _ => "generic",
    }
}

fn prop(name: &'static str, value: Value) -> (Cow<'static, str>, Value) {
    (Cow::Borrowed(name), value)
}

struct Build<'a, 'b> {
    d: &'b Doc<'a>,
    out: Vec<AxNode>,
    /// The nodes of the document's frame tree: (document index, iframe node) pairs found along the way.
    frames: Vec<(usize, usize)>,
}

impl Build<'_, '_> {
    /// Adds node `i` (and its subtree); returns its id when it was added.
    fn push(&mut self, n: AxNode) -> Vec<usize> {
        self.out.push(n);
        vec![self.out.len() - 1]
    }

    fn node(&mut self, i: usize, label: Option<usize>, depth: usize) -> Vec<usize> {
        let d = self.d;
        if depth > 500 {
            return Vec::new();
        }
        match d.kind.get(i).copied().unwrap_or(0) {
            3 => {
                let Some(&t) = d.text.get(&i).filter(|_| d.laid_out[i]) else { return Vec::new() };
                let mut s = String::new();
                push_words(&mut s, d.s(t));
                if s.is_empty() {
                    return Vec::new();
                }
                return self.push(AxNode { role: Cow::Borrowed("StaticText"), name: s, backend: d.backend[i], ..Default::default() });
            }
            1 => {}
            // The document, fragments and shadow roots: their children in place (not the browser's own).
            9 | 11 => {
                if d.shadow.get(&i).is_some_and(|&v| d.s(v) == "user-agent") {
                    return Vec::new();
                }
                return d.children[i].iter().flat_map(|&c| self.node(c, label, depth + 1)).collect();
            }
            _ => return Vec::new(),
        }
        let tag = d.tag(i);
        if matches!(tag, "SCRIPT" | "STYLE" | "NOSCRIPT" | "TEMPLATE" | "HEAD" | "META" | "LINK" | "TITLE")
            || d.attr(i, "aria-hidden") == Some("true")
            || d.attr(i, "hidden").is_some() && tag != "INPUT"
        {
            return Vec::new();
        }
        let role = role_of(d, i, tag);
        if role == "none" && tag == "INPUT" {
            return Vec::new();
        }
        if role == "Iframe" {
            if let Some(&doc) = d.frame_doc.get(&i) {
                self.frames.push((doc, i));
            }
            return self.push(AxNode { role: Cow::Borrowed("Iframe"), backend: d.backend[i], ..Default::default() });
        }
        let label = if tag == "LABEL" { Some(i) } else { label };
        // Children first (their ids), then this node.
        let kids: Vec<usize> = if matches!(tag, "SELECT" | "TEXTAREA") || matches!(role, "image") {
            Vec::new()
        } else {
            d.children[i].iter().flat_map(|&c| self.node(c, label, depth + 1)).collect()
        };
        // Boxes that aren't drawn (display: none) leave nothing; display: contents keeps its children.
        if !d.laid_out[i] && !matches!(tag, "INPUT" | "SELECT" | "TEXTAREA" | "OPTION") {
            return kids;
        }
        let mut props = Vec::new();
        let named = d.attr(i, "aria-label").map(str::to_string).filter(|s| !s.trim().is_empty()).or_else(|| d.labelled_by(i));
        let name = named.unwrap_or_else(|| match tag {
            "INPUT" | "SELECT" | "TEXTAREA" => {
                let by_for = d.attr(i, "id").and_then(|x| d.label_for.get(x)).map(|&l| d.content(l));
                let by_wrap = label.map(|l| d.content(l));
                let typ = d.attr(i, "type").unwrap_or("").to_ascii_lowercase();
                by_for
                    .filter(|s| !s.is_empty())
                    .or(by_wrap.filter(|s| !s.is_empty()))
                    .or_else(|| if matches!(typ.as_str(), "submit" | "button" | "reset") { d.attr(i, "value").map(str::to_string) } else { None })
                    .or_else(|| d.attr(i, "title").map(str::to_string))
                    .or_else(|| d.attr(i, "placeholder").map(str::to_string))
                    .or_else(|| (typ == "submit").then(|| "Submit".to_string()))
                    .unwrap_or_default()
            }
            "IMG" => d.attr(i, "alt").or_else(|| d.attr(i, "title")).unwrap_or("").to_string(),
            _ if matches!(role, "button" | "link" | "heading" | "option" | "tab" | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "treeitem" | "columnheader" | "checkbox" | "radio" | "switch") => {
                let c = d.content(i);
                if c.is_empty() { d.attr(i, "title").unwrap_or("").to_string() } else { c }
            }
            _ => d.attr(i, "title").unwrap_or("").to_string(),
        });
        let mut value = String::new();
        match tag {
            "INPUT" | "TEXTAREA" => {
                if !matches!(role, "textbox" | "searchbox" | "combobox" | "slider" | "spinbutton") {
                    // A checkbox's or button's "value" attribute is not something it shows.
                } else if let Some(&v) = d.input_value.get(&i) {
                    value = d.s(v).split_whitespace().collect::<Vec<_>>().join(" ");
                } else if tag == "TEXTAREA" {
                    value = d.content(i);
                }
                if matches!(role, "checkbox" | "radio") {
                    props.push(prop("checked", json!(if d.checked[i] { "true" } else { "false" })));
                    value.clear();
                }
                if matches!(role, "slider" | "spinbutton") {
                    if let Some(min) = d.attr(i, "min").and_then(|x| x.parse::<f64>().ok()) {
                        props.push(prop("valuemin", json!(min)));
                    }
                    if let Some(max) = d.attr(i, "max").and_then(|x| x.parse::<f64>().ok()) {
                        props.push(prop("valuemax", json!(max)));
                    }
                }
            }
            "SELECT" => {
                let chosen = d.children[i]
                    .iter()
                    .flat_map(|&c| if d.tag(c) == "OPTGROUP" { d.children[c].clone() } else { vec![c] })
                    .find(|&c| d.tag(c) == "OPTION" && d.selected[c])
                    .or_else(|| d.children[i].iter().copied().find(|&c| d.tag(c) == "OPTION"));
                if let Some(c) = chosen {
                    value = d.content(c);
                }
            }
            "A" => {
                if let Some(h) = d.attr(i, "href") {
                    props.push(prop("url", json!(h)));
                }
            }
            _ => {}
        }
        if role == "heading" {
            let level = tag.strip_prefix('H').and_then(|x| x.parse::<u64>().ok()).or_else(|| d.attr(i, "aria-level").and_then(|x| x.parse().ok())).unwrap_or(2);
            props.push(prop("level", json!(level)));
        }
        for (attr, p) in [("aria-expanded", "expanded"), ("aria-pressed", "pressed"), ("aria-selected", "selected"), ("aria-required", "required"), ("aria-disabled", "disabled")] {
            if let Some(v) = d.attr(i, attr) {
                props.push(prop(p, json!(v)));
            }
        }
        if let Some(v) = d.attr(i, "aria-checked") {
            props.push(prop("checked", json!(v)));
        }
        if d.attr(i, "disabled").is_some() {
            props.push(prop("disabled", json!(true)));
        }
        if d.attr(i, "required").is_some() {
            props.push(prop("required", json!(true)));
        }
        if tag == "DETAILS" || tag == "SUMMARY" {
            let open = if tag == "SUMMARY" { d.parent.get(i).and_then(|&p| (p >= 0).then(|| d.attr(p as usize, "open").is_some())).unwrap_or(false) } else { d.attr(i, "open").is_some() };
            props.push(prop("expanded", json!(open)));
        }
        let at = self.out.len();
        for &k in &kids {
            self.out[k].parent = Some(at);
        }
        let mut words = String::new();
        push_words(&mut words, &name);
        self.push(AxNode { role: Cow::Borrowed(role), name: words, value, props, backend: d.backend[i], children: kids, parent: None, ignored: false })
    }
}

/// The accessibility-shaped tree of every document in one DOM snapshot: (frame id, tree) in document order.
pub fn trees(snapshot: &Value) -> Vec<(String, Frame)> {
    let st: Vec<&str> = snapshot["strings"].as_array().into_iter().flatten().map(|s| s.as_str().unwrap_or("")).collect();
    let mut out = Vec::new();
    for doc in snapshot["documents"].as_array().into_iter().flatten() {
        let d = Doc::new(doc, &st);
        if d.parent.is_empty() {
            continue;
        }
        let mut b = Build { d: &d, out: Vec::new(), frames: Vec::new() };
        let kids = b.node(0, None, 0);
        let title = doc["title"].as_i64().and_then(|i| st.get(i as usize)).copied().unwrap_or("");
        let url = doc["documentURL"].as_i64().and_then(|i| st.get(i as usize)).copied().unwrap_or("");
        let root = b.out.len();
        for &k in &kids {
            b.out[k].parent = Some(root);
        }
        b.out.push(AxNode {
            role: Cow::Borrowed("RootWebArea"),
            name: title.to_string(),
            props: vec![prop("url", json!(url))],
            backend: d.backend[0],
            children: kids,
            ..Default::default()
        });
        let frame = doc["frameId"].as_i64().and_then(|i| st.get(i as usize)).copied().unwrap_or("").to_string();
        out.push((frame.clone(), Frame::built(&frame, b.out, root)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snap::{Frames, index_dom, nodes};

    /// A DOM snapshot of: <h1>Shop</h1><label for=q>Search</label><input id=q value=tea>
    /// <a href=/x>Go <b>now</b></a><select><option>A</option><option selected>B</option></select>
    /// <input type=checkbox checked aria-label=Agree><p>Plain words</p><div style=display:none><button>Hidden</button></div>
    fn page() -> Value {
        let s = [
            "#document", "HTML", "BODY", "H1", "#text", "Shop", "LABEL", "for", "q", "Search", "INPUT", "id", "value", "tea", "A",
            "href", "/x", "Go ", "B", "now", "SELECT", "OPTION", "A", "P", "Plain words", "type", "checkbox", "aria-label", "Agree",
            "DIV", "BUTTON", "Hidden", "frame1",
        ];
        // index: node
        // 0 #document, 1 HTML, 2 BODY, 3 H1, 4 "Shop", 5 LABEL, 6 "Search", 7 INPUT, 8 A, 9 "Go ", 10 B, 11 "now",
        // 12 SELECT, 13 OPTION, 14 "A", 15 OPTION, 16 "B", 17 INPUT checkbox, 18 P, 19 "Plain words", 20 DIV, 21 BUTTON, 22 "Hidden"
        let parent = [-1, 0, 1, 2, 3, 2, 5, 2, 2, 8, 8, 10, 2, 12, 13, 12, 15, 2, 2, 18, 2, 20, 21];
        let kind = [9, 1, 1, 1, 3, 1, 3, 1, 1, 3, 1, 3, 1, 1, 3, 1, 3, 1, 1, 3, 1, 1, 3];
        let name = [0, 1, 2, 3, 4, 6, 4, 10, 14, 4, 18, 4, 20, 21, 4, 21, 4, 10, 23, 4, 29, 30, 4];
        let value = [-1, -1, -1, -1, 5, -1, 9, -1, -1, 17, -1, 19, -1, -1, 22, -1, 18, -1, -1, 24, -1, -1, 31];
        let mut attrs: Vec<Vec<usize>> = vec![vec![]; 23];
        attrs[5] = vec![7, 8];
        attrs[7] = vec![11, 8, 12, 13];
        attrs[8] = vec![15, 16];
        attrs[17] = vec![25, 26, 27, 28];
        // Everything is laid out but the hidden div's subtree.
        let laid: Vec<usize> = (0..20).collect();
        let text: Vec<i64> = laid.iter().map(|&i| if kind[i] == 3 { value[i] } else { -1 }).collect();
        let bounds: Vec<Vec<f64>> = laid.iter().map(|&i| vec![0.0, i as f64 * 20.0, 100.0, 18.0]).collect();
        json!({
            "strings": s.to_vec(),
            "documents": [{
                "frameId": 32,
                "nodes": { "parentIndex": parent, "nodeType": kind, "nodeName": name, "nodeValue": value,
                    "backendNodeId": (100..123).collect::<Vec<i64>>(), "attributes": attrs,
                    "inputValue": { "index": [7], "value": [13] }, "inputChecked": { "index": [17] },
                    "optionSelected": { "index": [15] } },
                "layout": { "nodeIndex": laid, "bounds": bounds, "text": text, "styles": [] }
            }]
        })
    }

    #[test]
    fn a_big_page_reads_from_its_dom_snapshot_alone() {
        let snap = page();
        let mut t = trees(&snap);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, "frame1");
        let mut dom = HashMap::new();
        for (_, facts, _) in index_dom(&snap, (0.0, 0.0)).docs {
            for (b, f) in facts {
                dom.insert((0, b), f);
            }
        }
        let f = Frames { frames: vec![t.remove(0).1], dom, owners: HashMap::new() };
        let lines: Vec<String> = nodes(&f).iter().map(|n| format!("{} {:?} {:?} {:?}", n.role, n.name, n.value, n.checked)).collect();
        assert_eq!(
            lines,
            [
                "heading \"Shop\" None None",
                "edit \"Search\" Some(\"tea\") None",
                "link \"Go now\" Some(\"/x\") None",
                "combobox \"\" Some(\"B\") None",
                "checkbox \"Agree\" None Some(true)",
                "text \"Plain words\" None None",
            ],
            "{lines:#?}"
        );
    }
}
