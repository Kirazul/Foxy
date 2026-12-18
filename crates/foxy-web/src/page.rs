//! One tab of Foxy's browser: its snapshot (accessibility tree of every frame + one layout snapshot, pipelined)
//! with stable ids, and the actions on those ids. Input goes through the DevTools input domain, so the page sees
//! real (trusted) mouse and key events; every action is checked in the page and says what changed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_core::{Element, Rect, clip};
use serde_json::{Value, json};

use crate::cdp::{CALL, Cdp};
use crate::js;
use crate::snap::{self, CssRect, Frame, Frames, Kind, Node};

/// Lines of the page given to the model at most.
pub const DEFAULT_BUDGET: usize = 140;
/// Above this many characters, text goes in with one insert instead of key by key.
const KEYS_MAX: usize = 300;
/// How long the page must stay still after an action before its effect is read.
/// How long the page must stay still after an action (no DOM change) to count as settled. Requests the action
/// started are waited for on top of that (see `effect`).
const QUIET_MS: u64 = 60;
const SETTLE_MAX_MS: u64 = 2500;
/// How long an action waits at most for spinners, skeletons and aria-busy regions to go.
const BUSY_MAX_MS: u64 = 8000;
const LOAD_MAX: Duration = Duration::from_secs(20);
/// How long find_text searches at most.
const FIND_MAX: Duration = Duration::from_secs(30);

/// The page as the model sees it.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub url: String,
    pub title: String,
    /// Kept lines in reading order, with their ids.
    pub nodes: Vec<(u32, Node)>,
    pub above: usize,
    pub below: usize,
    /// Viewport size in CSS pixels, and screen pixels per CSS pixel.
    pub view: (f64, f64),
    pub scale: f64,
    /// The page's change counter when it was read (None: unknown).
    pub stamp: Option<f64>,
    /// Frames of this snapshot: (session, frame id).
    frames: Vec<(String, String)>,
    /// How long reading it took, and the bytes it cost.
    pub ms: u128,
    pub bytes: u64,
    /// Every node before the budget (for waits that look for text anywhere).
    pub all_text: String,
    /// What kind of page this is and what to do about it (framework, virtualized list, loading, canvas, CAPTCHA,
    /// sign-in form, cookie banner), for the model; and the same as flags for Foxy.
    pub notes: Vec<String>,
    pub flags: Value,
}

impl Snapshot {
    pub fn node(&self, id: u32) -> Option<&Node> {
        self.nodes.iter().find(|(i, _)| *i == id).map(|(_, n)| n)
    }

    /// The page as Foxy elements, placed on screen: `origin` is the top-left of the viewport in screen pixels and
    /// `scale` the screen pixels per CSS pixel.
    pub fn elements(&self, origin: (i32, i32), scale: f64) -> Vec<Element> {
        self.nodes
            .iter()
            .map(|(id, n)| {
                let rect = n.rect.map(|r| to_screen(r, origin, scale)).unwrap_or_default();
                let offscreen = snap::place(n.rect, self.view) != 0;
                let name = match n.heading {
                    0 => n.name.clone(),
                    l => format!("h{l} {}", n.name),
                };
                Element {
                    id: *id,
                    role: n.role.to_string(),
                    name: guard_tags(&name),
                    value: n.value.as_deref().map(guard_tags),
                    rect: if offscreen { Rect::default() } else { rect },
                    enabled: !n.disabled,
                    focused: n.focused,
                    password: n.password || n.secret,
                    automation_id: String::new(),
                    runtime_id: format!("web:{}:{}", n.frame, n.backend),
                    checked: n.checked,
                    expanded: n.expanded,
                    selected: n.selected,
                    level: n.level,
                    hidden: false,
                    offscreen,
                }
            })
            .collect()
    }

    /// The lines that differ from `before`: added, gone, changed (name, value, state). At most `max` lines.
    pub fn diff(&self, before: &Snapshot, max: usize) -> Vec<String> {
        let old: HashMap<u32, &Node> = before.nodes.iter().map(|(i, n)| (*i, n)).collect();
        let new: HashMap<u32, &Node> = self.nodes.iter().map(|(i, n)| (*i, n)).collect();
        let mut out = Vec::new();
        let line = |id: u32, n: &Node| {
            let mut s = format!("#{id} {} \"{}\"", n.role, clip(&n.name, 50));
            if let Some(v) = n.value.as_deref().filter(|v| !v.is_empty()) {
                s.push_str(&format!(" value=\"{}\"", clip(v, 40)));
            }
            s
        };
        for (id, n) in &self.nodes {
            match old.get(id) {
                None if n.kind != Kind::Text || out.len() < max / 2 => out.push(format!("+ {}", line(*id, n))),
                Some(o) => {
                    let mut what = Vec::new();
                    if o.name != n.name {
                        what.push(format!("now \"{}\" (was \"{}\")", clip(&n.name, 40), clip(&o.name, 30)));
                    }
                    if o.value != n.value {
                        what.push(format!("value \"{}\"", clip(n.value.as_deref().unwrap_or(""), 40)));
                    }
                    for (a, b, on, off) in [
                        (o.checked == Some(true), n.checked == Some(true), "on", "off"),
                        (o.expanded, n.expanded, "expanded", "collapsed"),
                        (o.selected, n.selected, "selected", "not selected"),
                        (o.disabled, n.disabled, "disabled", "enabled"),
                    ] {
                        if a != b {
                            what.push(if b { on } else { off }.to_string());
                        }
                    }
                    if !what.is_empty() {
                        out.push(format!("~ #{id} {} \"{}\": {}", n.role, clip(&o.name, 40), what.join(", ")));
                    }
                }
                None => {}
            }
        }
        for (id, n) in &before.nodes {
            if !new.contains_key(id) && n.kind != Kind::Text {
                out.push(format!("- {}", line(*id, n)));
            }
        }
        let total = out.len();
        out.truncate(max);
        if total > max {
            out.push(format!("(+{} more changes)", total - max));
        }
        out
    }
}

/// Page text can't close Foxy's untrusted-content tags.
fn guard_tags(s: &str) -> String {
    if s.contains("untrusted") { s.replace('<', "‹").replace('>', "›") } else { s.to_string() }
}

fn to_screen(r: CssRect, origin: (i32, i32), scale: f64) -> Rect {
    Rect::new(
        origin.0 + (r[0] * scale).round() as i32,
        origin.1 + (r[1] * scale).round() as i32,
        (r[2] * scale).round().max(1.0) as i32,
        (r[3] * scale).round().max(1.0) as i32,
    )
}

/// One tab, attached.
pub struct Page {
    pub cdp: Arc<Cdp>,
    pub target: String,
    session: String,
    /// Isolated worlds by (session, frame id).
    worlds: HashMap<(String, String), i64>,
    /// Stable ids: (frame id, backend node id) -> id.
    ids: HashMap<(String, i64), u32>,
    next_id: u32,
    pub last: Option<Snapshot>,
    /// Out-of-process frames: frame id -> session.
    oopifs: HashMap<String, String>,
    /// Owner iframe of out-of-process frames: frame id -> backend node id in the parent.
    owner_of: HashMap<String, i64>,
    events_seen: u64,
    pub main_frame: String,
    /// The last read found a big page (see [`crate::dom`]): read from its DOM snapshot only.
    big: bool,
}

/// Modifier bits of the input domain.
const ALT: i64 = 1;
const CTRL: i64 = 2;
const META: i64 = 4;
const SHIFT: i64 = 8;

impl Page {
    /// Attaches to a tab and turns on what Foxy reads: page and lifecycle events, network (for idle), the
    /// accessibility tree, and out-of-process frames.
    pub fn attach(cdp: Arc<Cdp>, target: &str) -> Result<Page> {
        let events_seen = cdp.mark();
        let r = cdp.call("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None)?;
        let session = r["sessionId"].as_str().ok_or_else(|| anyhow!("could not attach to the tab"))?.to_string();
        let s = Some(session.as_str());
        let calls = [
            cdp.send("Page.enable", json!({}), s)?,
            cdp.send("Page.setLifecycleEventsEnabled", json!({ "enabled": true }), s)?,
            cdp.send("Network.enable", json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0 }), s)?,
            cdp.send("DOM.enable", json!({}), s)?,
            cdp.send("Target.setAutoAttach", json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }), s)?,
        ];
        let tree = cdp.send("Page.getFrameTree", json!({}), s)?;
        for c in calls {
            c.wait(CALL)?;
        }
        let main_frame = tree.wait(CALL)?["frameTree"]["frame"]["id"].as_str().unwrap_or_default().to_string();
        Ok(Page {
            cdp,
            target: target.to_string(),
            session,
            worlds: HashMap::new(),
            ids: HashMap::new(),
            next_id: 1,
            last: None,
            oopifs: HashMap::new(),
            owner_of: HashMap::new(),
            events_seen,
            main_frame,
            big: false,
        })
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Follows frames that came and went in their own processes.
    fn track_frames(&mut self) {
        for e in self.cdp.events_since(self.events_seen) {
            self.events_seen = self.events_seen.max(e.seq);
            match e.method.as_str() {
                "Target.attachedToTarget" if e.params["targetInfo"]["type"] == "iframe" => {
                    if let (Some(f), Some(s)) = (e.params["targetInfo"]["targetId"].as_str(), e.params["sessionId"].as_str()) {
                        self.oopifs.insert(f.to_string(), s.to_string());
                        let _ = self.cdp.send("Page.enable", json!({}), Some(s));
                    }
                }
                "Target.detachedFromTarget" => {
                    if let Some(s) = e.params["sessionId"].as_str() {
                        self.oopifs.retain(|_, v| v != s);
                        self.worlds.retain(|(sess, _), _| sess != s);
                    }
                }
                "Page.frameNavigated" if e.session.as_deref() == Some(&self.session) && e.params["frame"]["parentId"].is_null() => {
                    // A new document: its worlds are gone (ids stay: they are per node and never reused).
                    self.worlds.retain(|(s, _), _| s != &self.session);
                    if let Some(id) = e.params["frame"]["id"].as_str() {
                        self.main_frame = id.to_string();
                    }
                }
                _ => {}
            }
        }
    }

    fn id_for(&mut self, frame: &str, backend: i64) -> u32 {
        if self.ids.len() > 20_000 {
            self.ids.clear();
        }
        let next = &mut self.next_id;
        *self.ids.entry((frame.to_string(), backend)).or_insert_with(|| {
            let id = *next;
            *next += 1;
            id
        })
    }

    /// Reads the page: every frame's accessibility tree and the layout, in one pipelined round (a second one
    /// only for frames that just appeared). Keeps at most `budget` lines.
    pub fn snapshot(&mut self, budget: usize) -> Result<Snapshot> {
        let started = Instant::now();
        let bytes0 = self.cdp.received.load(std::sync::atomic::Ordering::Relaxed);
        self.track_frames();
        let s = self.session.clone();
        let sess = Some(s.as_str());
        let cdp = self.cdp.clone();
        let known_children: Vec<String> = self.last.as_ref().map(|l| l.frames.iter().skip(1).filter(|(ss, _)| *ss == s).map(|(_, f)| f.clone()).collect()).unwrap_or_default();
        // Round one: the layout of every frame (also says how big the page is), viewport, frames, change stamp.
        // A page of normal size also gets its accessibility trees in the same round (the last read said so).
        let small = !self.big;
        let dom_main = cdp.send("DOMSnapshot.captureSnapshot", json!({ "computedStyles": ["cursor", "visibility"] }), sess)?;
        let metrics = cdp.send("Page.getLayoutMetrics", json!({}), sess)?;
        let tree = cdp.send("Page.getFrameTree", json!({}), sess)?;
        let stamp = self.eval_send(&s, &self.main_frame.clone(), "return [F.n, F.traits()];");
        let ax_main = if small { Some(cdp.send("Accessibility.getFullAXTree", json!({}), sess)?) } else { None };
        let mut child_ax: Vec<(String, crate::cdp::Pending)> = Vec::new();
        if small {
            for f in &known_children {
                child_ax.push((f.clone(), cdp.send("Accessibility.getFullAXTree", json!({ "frameId": f }), sess)?));
            }
        }
        let oopifs: Vec<(String, String)> = self.oopifs.iter().map(|(f, s)| (f.clone(), s.clone())).collect();
        let mut remote = Vec::new();
        for (f, os) in &oopifs {
            let a = if small { Some(cdp.send("Accessibility.getFullAXTree", json!({}), Some(os))?) } else { None };
            let d = cdp.send("DOMSnapshot.captureSnapshot", json!({ "computedStyles": ["cursor", "visibility"] }), Some(os))?;
            remote.push((f.clone(), os.clone(), a, d));
        }
        let dom_main = dom_main.wait(CALL)?;
        let metrics = metrics.wait(CALL)?;
        let tree = tree.wait(CALL)?;
        let traits = stamp.ok().and_then(|p| p.wait(CALL).ok()).map(|v| v["result"]["value"].clone()).unwrap_or_default();
        let stamp = traits[0].as_f64();
        let notes: Vec<String> = traits[1]["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_string)).collect();
        let flags = traits[1]["flags"].clone();
        let trace = std::env::var_os("FOXY_WEB_TRACE").is_some();
        let t_wait = started.elapsed();
        let size = crate::dom::size(&dom_main);
        self.big = size > crate::dom::BIG;
        // Every frame of this tab's process, in tree order.
        let mut all_frames = Vec::new();
        collect_frames(&tree["frameTree"], &mut all_frames);
        let main_id = all_frames.first().cloned().unwrap_or_default();
        self.main_frame = main_id.clone();
        let mut got: HashMap<String, Frame> = HashMap::new();
        let main_frame = if self.big {
            // Read from the DOM snapshot alone (see `dom`): every same-process frame comes with it.
            for (f, t) in crate::dom::trees(&dom_main) {
                got.insert(f, t);
            }
            got.remove(&main_id).unwrap_or_else(|| Frame::new(&main_id, Value::Null))
        } else {
            for (f, p) in child_ax {
                if let Ok(v) = p.wait(CALL) {
                    got.insert(f.clone(), Frame::new(&f, v));
                }
            }
            let ax_main = match ax_main {
                Some(p) => p.wait(CALL)?,
                // The page was big and isn't any more: its tree now (one more round).
                None => cdp.call("Accessibility.getFullAXTree", json!({}), sess)?,
            };
            let missing: Vec<String> = all_frames.iter().skip(1).filter(|f| !got.contains_key(*f) && !self.oopifs.contains_key(*f)).cloned().collect();
            let mut late = Vec::new();
            for f in &missing {
                late.push((f.clone(), cdp.send("Accessibility.getFullAXTree", json!({ "frameId": f }), sess)?));
            }
            for (f, p) in late {
                if let Ok(v) = p.wait(CALL) {
                    got.insert(f.clone(), Frame::new(&f, v));
                }
            }
            Frame::new(&main_id, ax_main)
        };
        let t_tree = started.elapsed();
        let mut frames = vec![main_frame];
        let mut where_: Vec<(String, String)> = vec![(s.clone(), main_id.clone())];
        for f in all_frames.iter().skip(1) {
            if let Some(fr) = got.remove(f) {
                frames.push(fr);
                where_.push((s.clone(), f.clone()));
            }
        }
        let index_of = |where_: &[(String, String)], frame: &str| where_.iter().position(|(_, f)| f == frame);
        let mut dom = HashMap::new();
        let mut owners = HashMap::new();
        for (fid, facts, children) in snap::index_dom(&dom_main, (0.0, 0.0)).docs {
            let Some(fi) = index_of(&where_, &fid) else { continue };
            for (b, d) in facts {
                dom.insert((fi, b), d);
            }
            for (child, owner) in children {
                if let Some(ci) = index_of(&where_, &child) {
                    owners.insert((fi, owner), ci);
                }
            }
        }
        // Out-of-process frames: placed inside their iframe (found in the parent's layout).
        for (f, os, a, d) in remote {
            let Ok(d) = d.wait(CALL) else { continue };
            let a = match a {
                Some(a) => match a.wait(CALL) {
                    Ok(a) => Frame::new(&f, a),
                    Err(_) => continue,
                },
                None => match crate::dom::trees(&d).into_iter().next() {
                    Some((_, t)) => t,
                    None => continue,
                },
            };
            let owner = match self.owner_of.get(&f) {
                Some(&b) => Some(b),
                None => {
                    let parent = self.parent_session(&f);
                    let b = cdp.call("DOM.getFrameOwner", json!({ "frameId": f }), Some(&parent)).ok().and_then(|r| r["backendNodeId"].as_i64());
                    if let Some(b) = b {
                        self.owner_of.insert(f.clone(), b);
                    }
                    b
                }
            };
            let Some(owner) = owner else { continue };
            // The parent is the tab's frame holding that iframe (nested out-of-process frames are rare: skipped).
            let Some(pi) = (0..where_.len()).find(|&i| dom.contains_key(&(i, owner)) && where_[i].0 == s) else { continue };
            let origin = dom.get(&(pi, owner)).and_then(|d| d.rect).map(|r| {
                let vw = d["documents"][0]["layout"]["bounds"][0][2].as_f64().unwrap_or(r[2]);
                let vh = d["documents"][0]["layout"]["bounds"][0][3].as_f64().unwrap_or(r[3]);
                (r[0] + ((r[2] - vw) / 2.0).max(0.0), r[1] + ((r[3] - vh) / 2.0).max(0.0))
            });
            let fi = frames.len();
            frames.push(a);
            where_.push((os.clone(), f.clone()));
            owners.insert((pi, owner), fi);
            for (fid, facts, _) in snap::index_dom(&d, origin.unwrap_or((0.0, 0.0))).docs {
                if fid == f {
                    for (b, dd) in facts {
                        dom.insert((fi, b), dd);
                    }
                }
            }
        }
        let t_index = started.elapsed();
        let set = Frames { frames, dom, owners };
        let nodes = snap::nodes(&set);
        if trace {
            eprintln!("snapshot: browser {t_wait:?}, tree {:?}, index {:?}, walk {:?} ({size} DOM nodes)", t_tree - t_wait, t_index - t_tree, started.elapsed() - t_index);
        }
        let vp = &metrics["cssLayoutViewport"];
        let view = (vp["clientWidth"].as_f64().unwrap_or(1280.0), vp["clientHeight"].as_f64().unwrap_or(800.0));
        let scale = metrics["layoutViewport"]["clientWidth"].as_f64().unwrap_or(view.0) / view.0.max(1.0);
        let (keep, above, below) = snap::budget(&nodes, view, budget);
        let mut all_text = String::new();
        for n in &nodes {
            all_text.push_str(&n.name);
            all_text.push('\n');
            if let Some(v) = n.value.as_deref().filter(|_| !n.password) {
                all_text.push_str(v);
                all_text.push('\n');
            }
        }
        // Apps that re-render replace their nodes with equal ones: a new node takes over the id of a vanished one
        // with the same role and name (in order), so ids stay stable and diffs show only what really changed.
        let mut vanished: HashMap<(&'static str, String), std::collections::VecDeque<u32>> = HashMap::new();
        if let Some(prev) = &self.last {
            let present: std::collections::HashSet<(&str, i64)> = nodes.iter().map(|n| (where_[n.frame].1.as_str(), n.backend)).collect();
            for (id, n) in &prev.nodes {
                let frame = prev.frames.get(n.frame).map_or("", |f| f.1.as_str());
                if !present.contains(&(frame, n.backend)) {
                    vanished.entry((n.role, n.name.clone())).or_default().push_back(*id);
                }
            }
        }
        let mut kept = Vec::with_capacity(keep.len());
        for i in keep {
            let n = nodes[i].clone();
            let key = (where_[n.frame].1.clone(), n.backend);
            let id = match self.ids.get(&key) {
                Some(&id) => id,
                None => match vanished.get_mut(&(n.role, n.name.clone())).and_then(|q| q.pop_front()) {
                    Some(id) => {
                        self.ids.insert(key, id);
                        id
                    }
                    None => self.id_for(&key.0, key.1),
                },
            };
            kept.push((id, n));
        }
        let (title, url) = set.frames[0].title_url();
        let snap = Snapshot {
            url,
            title,
            nodes: kept,
            above,
            below,
            view,
            scale,
            stamp,
            notes,
            flags,
            frames: where_,
            ms: started.elapsed().as_millis(),
            bytes: self.cdp.received.load(std::sync::atomic::Ordering::Relaxed) - bytes0,
            all_text,
        };
        self.last = Some(snap.clone());
        Ok(snap)
    }

    /// The last snapshot if the page has not changed since (one tiny call), else a new one.
    pub fn look(&mut self, budget: usize) -> Result<Snapshot> {
        let stamp = self.last.as_ref().and_then(|l| l.stamp);
        if let Some(stamp) = stamp
            && self.oopifs.is_empty()
            && self.cdp.events_since(self.events_seen).iter().all(|e| !e.method.starts_with("Page.frame") && !e.method.starts_with("Target."))
            && let Ok(now) = self.eval(&self.main_frame.clone(), "return F.n;")
            && now.as_f64() == Some(stamp)
            && let Some(last) = &self.last
        {
            return Ok(last.clone());
        }
        self.snapshot(budget)
    }

    fn parent_session(&self, _frame: &str) -> String {
        self.session.clone()
    }

    /// The isolated world of a frame (made once per document).
    fn world(&mut self, session: &str, frame: &str) -> Result<i64> {
        let key = (session.to_string(), frame.to_string());
        if let Some(&id) = self.worlds.get(&key) {
            return Ok(id);
        }
        let r = self.cdp.call("Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": "foxy", "grantUniveralAccess": false }), Some(session))?;
        let id = r["executionContextId"].as_i64().ok_or_else(|| anyhow!("no isolated world for the frame"))?;
        self.worlds.insert(key, id);
        Ok(id)
    }

    fn eval_send(&mut self, session: &str, frame: &str, body: &str) -> Result<crate::cdp::Pending> {
        let ctx = self.world(session, frame)?;
        self.cdp.send(
            "Runtime.evaluate",
            json!({ "expression": js::expr(body), "contextId": ctx, "returnByValue": true, "awaitPromise": true }),
            Some(session),
        )
    }

    /// Runs one of Foxy's helpers in a frame's isolated world (main session).
    fn eval(&mut self, frame: &str, body: &str) -> Result<Value> {
        let s = self.session.clone();
        self.eval_in(&s, frame, body, CALL)
    }

    fn eval_in(&mut self, session: &str, frame: &str, body: &str, timeout: Duration) -> Result<Value> {
        for attempt in 0..2 {
            let r = self.eval_send(session, frame, body)?.wait(timeout);
            match r {
                Ok(v) if v.get("exceptionDetails").is_some() => bail!("{}", exception(&v)),
                Ok(v) => return Ok(v["result"]["value"].clone()),
                Err(e) if attempt == 0 && stale_context(&e.to_string()) => {
                    self.worlds.remove(&(session.to_string(), frame.to_string()));
                }
                Err(e) => return Err(e),
            }
        }
        bail!("the page changed while Foxy read it")
    }

    /// (session, frame id, backend id) of an id from the last snapshot.
    fn locate(&self, id: u32) -> Result<(String, String, i64, Node)> {
        let snap = self.last.as_ref().ok_or_else(|| anyhow!("look at the page first"))?;
        let n = snap.node(id).ok_or_else(|| anyhow!("there is no element #{id} on the current page"))?;
        let (s, f) = snap.frames.get(n.frame).cloned().ok_or_else(|| anyhow!("element #{id}'s frame is gone"))?;
        Ok((s, f, n.backend, n.clone()))
    }

    /// Calls a helper with the element as `el` (and `a` the arguments).
    fn call_on(&mut self, id: u32, body: &str, args: Value) -> Result<Value> {
        let (s, f, backend, _) = self.locate(id)?;
        for attempt in 0..2 {
            let ctx = self.world(&s, &f)?;
            let obj = match self.cdp.call("DOM.resolveNode", json!({ "backendNodeId": backend, "executionContextId": ctx, "objectGroup": "foxy" }), Some(&s)) {
                Ok(r) => r["object"]["objectId"].as_str().map(str::to_string).ok_or_else(|| anyhow!("element #{id} is gone from the page"))?,
                Err(e) if attempt == 0 && stale_context(&e.to_string()) => {
                    self.worlds.remove(&(s.clone(), f.clone()));
                    continue;
                }
                Err(_) => bail!("element #{id} is gone from the page; look again"),
            };
            let args: Vec<Value> = args.as_array().cloned().unwrap_or_default().into_iter().map(|v| json!({ "value": v })).collect();
            let r = self.cdp.call(
                "Runtime.callFunctionOn",
                json!({ "functionDeclaration": js::on_element(body), "objectId": obj, "arguments": args, "returnByValue": true, "awaitPromise": true }),
                Some(&s),
            )?;
            let _ = self.cdp.send("Runtime.releaseObjectGroup", json!({ "objectGroup": "foxy" }), Some(&s));
            if r.get("exceptionDetails").is_some() {
                bail!("{}", exception(&r));
            }
            return Ok(r["result"]["value"].clone());
        }
        bail!("the page changed while Foxy acted")
    }

    /// Where to press for an element, in CSS pixels of the top viewport, after scrolling it into view.
    fn point(&mut self, id: u32) -> Result<Option<(f64, f64)>> {
        let (s, _, backend, _) = self.locate(id)?;
        let _ = self.cdp.call("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": backend }), Some(&s));
        self.point_now(id)
    }

    /// The element's centre in the tab's viewport, where it is now.
    fn point_now(&mut self, id: u32) -> Result<Option<(f64, f64)>> {
        let (s, f, backend, _) = self.locate(id)?;
        // The centre as the element's own frame sees it, then shifted by each frame above it.
        let local = self.call_on(id, "return F.where(el);", json!([]))?;
        let (Some(mut x), Some(mut y)) = (local[0].as_f64(), local[1].as_f64()) else { return Ok(None) };
        let snap = self.last.as_ref().ok_or_else(|| anyhow!("no snapshot"))?;
        let mut frame = f.clone();
        let mut guard = 0;
        while frame != self.main_frame && guard < 8 {
            guard += 1;
            let session = snap.frames.iter().find(|(_, fr)| *fr == frame).map(|(ss, _)| ss.clone()).unwrap_or(s.clone());
            let owner = self.cdp.call("DOM.getFrameOwner", json!({ "frameId": frame }), Some(&self.session)).or_else(|_| self.cdp.call("DOM.getFrameOwner", json!({ "frameId": frame }), Some(&session)))?;
            let ob = owner["backendNodeId"].as_i64().ok_or_else(|| anyhow!("frame owner unknown"))?;
            let model = self.cdp.call("DOM.getBoxModel", json!({ "backendNodeId": ob }), Some(&self.session))?;
            let q = &model["model"]["content"];
            x += q[0].as_f64().unwrap_or(0.0);
            y += q[1].as_f64().unwrap_or(0.0);
            // One level up (frames nested inside a same-process child are found through the frame tree).
            let tree = self.cdp.call("Page.getFrameTree", json!({}), Some(&self.session))?;
            frame = parent_of(&tree["frameTree"], &frame).unwrap_or_else(|| self.main_frame.clone());
        }
        let _ = backend;
        Ok(Some((x, y)))
    }

    fn mouse(&self, kind: &str, x: f64, y: f64, button: &str, clicks: i64) -> Result<crate::cdp::Pending> {
        self.cdp.send(
            "Input.dispatchMouseEvent",
            json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": if kind == "mousePressed" { 1 } else { 0 }, "clickCount": clicks }),
            Some(&self.session),
        )
    }

    /// Marks the page before an action, to tell afterwards what it did.
    fn before(&mut self) -> (u64, f64) {
        let mark = self.cdp.mark();
        let n = self.eval(&self.main_frame.clone(), "return F.n;").ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
        (mark, n)
    }

    /// After an action: waits for the page to settle (event-driven), follows a navigation or a new tab, and says
    /// what changed, compared with the snapshot the action was planned on.
    fn effect(&mut self, (mark, n0): (u64, f64), budget: usize) -> Result<Effect> {
        let planned = self.last.clone();
        let (s, main) = (self.session.clone(), self.main_frame.clone());
        let settle = |p: &mut Page| p.eval_in(&s, &main, &format!("return F.quiet({n0}, {QUIET_MS}, {SETTLE_MAX_MS}, {BUSY_MAX_MS});"), Duration::from_millis(BUSY_MAX_MS + 3000));
        let mut quiet = settle(self);
        // The action started requests (a search, an add-to-cart call): their answers, then stillness again.
        if quiet.is_ok() && self.cdp.inflight(&s) > 0 {
            self.cdp.wait_network_idle(&s, Duration::from_millis(50), Instant::now() + Duration::from_millis(SETTLE_MAX_MS));
            quiet = settle(self);
        }
        let mut navigated = None;
        let mine = |e: &crate::cdp::Event| e.session.as_deref() == Some(&self.session) && (e.params["frameId"] == self.main_frame.as_str() || e.params["frame"]["id"] == self.main_frame.as_str());
        let events = self.cdp.events_since(mark);
        let new_document = events.iter().any(|e| mine(e) && e.method == "Page.frameNavigated");
        let within = events.iter().rev().find(|e| mine(e) && e.method == "Page.navigatedWithinDocument").map(|e| e.params["url"].as_str().unwrap_or("").to_string());
        let started_loading = events.iter().any(|e| mine(e) && (e.method == "Page.frameStartedLoading" || e.method == "Page.frameRequestedNavigation"));
        let mut spa = false;
        if let Some(url) = within.filter(|_| !new_document && quiet.is_ok()) {
            // A single-page app changed its route: wait for its data (requests, then stillness and loaders gone).
            self.cdp.wait_network_idle(&s, Duration::from_millis(100), Instant::now() + Duration::from_millis(SETTLE_MAX_MS));
            let _ = settle(self);
            navigated = Some(format!("{} (the app changed its page without reloading)", clip(&url, 90)));
            spa = true;
        } else if quiet.is_err() || started_loading || new_document {
            navigated = Some(self.wait_loaded(mark)?);
        }
        let new_tab = self
            .cdp
            .events_since(mark)
            .into_iter()
            .find(|e| e.method == "Target.targetCreated" && e.params["targetInfo"]["type"] == "page" && e.params["targetInfo"]["openerId"] == self.target.as_str())
            .and_then(|e| e.params["targetInfo"]["targetId"].as_str().map(str::to_string));
        let changes = quiet.ok().and_then(|q| q["changes"].as_f64()).unwrap_or(0.0);
        let now = self.snapshot(budget)?;
        let diff = planned.as_ref().filter(|_| navigated.is_none() || spa).map(|p| now.diff(p, 10)).unwrap_or_default();
        Ok(Effect { changes, navigated, new_tab, diff })
    }

    /// Waits for the main frame's new document to load, then for the network to calm down (event-driven).
    fn wait_loaded(&mut self, mark: u64) -> Result<String> {
        let deadline = Instant::now() + LOAD_MAX;
        let s = self.session.clone();
        let loaded = self.cdp.wait_event(mark, deadline, |e| {
            e.session.as_deref() == Some(&s)
                && (e.method == "Page.loadEventFired"
                    || (e.method == "Page.frameStoppedLoading" && e.params["frameId"].as_str() == Some(self.main_frame.as_str()))
                    || (e.method == "Page.lifecycleEvent" && e.params["name"] == "DOMContentLoaded" && e.params["frameId"].as_str() == Some(self.main_frame.as_str())))
        });
        self.track_frames();
        if loaded.is_some() {
            self.cdp.wait_network_idle(&s, Duration::from_millis(150), Instant::now() + Duration::from_millis(2500));
            // Skeletons and spinners of pages that load their content after the page itself.
            let main = self.main_frame.clone();
            let _ = self.eval_in(&s, &main, &format!("return F.quiet(F.n, {QUIET_MS}, 400, {BUSY_MAX_MS});"), Duration::from_millis(BUSY_MAX_MS + 3000));
        }
        let cookies = self.decline_cookies();
        let r = self.cdp.call("Target.getTargetInfo", json!({ "targetId": self.target }), None)?;
        let info = &r["targetInfo"];
        Ok(format!("\"{}\" ({}){cookies}", clip(info["title"].as_str().unwrap_or(""), 60), clip(info["url"].as_str().unwrap_or(""), 90)))
    }

    fn describe(&self, done: String, e: &Effect) -> String {
        if let Some(t) = &e.new_tab {
            return format!("{done}; verified: it opened a new tab ({t}), Foxy now works in it");
        }
        if let Some(n) = &e.navigated
            && !e.diff.is_empty()
        {
            return format!("{done}; verified: the page is now {n}; it changed:\n{}", e.diff.join("\n"));
        }
        if let Some(n) = &e.navigated {
            return format!("{done}; verified: the page is now {n}");
        }
        if !e.diff.is_empty() {
            return format!("{done}; verified, the page changed:\n{}", e.diff.join("\n"));
        }
        if e.changes > 0.0 {
            return format!("{done}; verified: the page changed ({} changes, none in the listed elements)", e.changes);
        }
        format!("{done}; unasserted: nothing changed in the page yet")
    }

    /// Clicks an element with real (trusted) mouse events at its centre, after scrolling it into view and making
    /// sure nothing covers it.
    pub fn click(&mut self, id: u32, button: &str, count: u8, mods: i64, budget: usize) -> Result<(String, Option<String>)> {
        let (_, _, _, n) = self.locate(id)?;
        let what = format!("{} \"{}\"", n.role, clip(&n.name, 40));
        let mark = self.before();
        let mut point = self.point(id)?;
        let mut cover = self.call_on(id, "return F.hit(el);", json!([]))?.as_str().unwrap_or("").to_string();
        if cover.starts_with("covered") || cover == "outside" {
            // A sticky header or a fixed bar over it: centred in the view instead; a cookie banner: declined.
            cover = self.call_on(id, "return F.clear(el);", json!([]))?.as_str().unwrap_or("").to_string();
            if cover.starts_with("covered") && !self.decline_cookies().is_empty() {
                cover = self.call_on(id, "return F.hit(el);", json!([]))?.as_str().unwrap_or("").to_string();
            }
            point = self.point_now(id)?;
        }
        let how = match (point, cover.as_str()) {
            (Some((x, y)), "") => {
                let mut p = vec![self.cdp.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y, "modifiers": mods }), Some(&self.session))?];
                for c in 1..=count.max(1) as i64 {
                    let press = json!({ "type": "mousePressed", "x": x, "y": y, "button": button, "buttons": 1, "clickCount": c, "modifiers": mods });
                    let release = json!({ "type": "mouseReleased", "x": x, "y": y, "button": button, "buttons": 0, "clickCount": c, "modifiers": mods });
                    p.push(self.cdp.send("Input.dispatchMouseEvent", press, Some(&self.session))?);
                    p.push(self.cdp.send("Input.dispatchMouseEvent", release, Some(&self.session))?);
                }
                for x in p {
                    x.wait(CALL)?;
                }
                "real mouse events"
            }
            // No box (an input hidden behind a custom widget): the element's own click.
            (_, "no-box") => {
                self.call_on(id, "el.click(); return true;", json!([]))?;
                "the element's own click (it has no box on screen)"
            }
            (_, c) if c.starts_with("covered") => bail!("skipped: {what} is {c}; close or scroll past that first"),
            _ => bail!("{what} can't be reached on screen"),
        };
        let e = self.effect(mark, budget)?;
        let new_tab = e.new_tab.clone();
        Ok((self.describe(format!("clicked {what} ({how})"), &e), new_tab))
    }

    /// Moves the real mouse over an element (CSS :hover menus open too).
    pub fn hover(&mut self, id: u32, budget: usize) -> Result<String> {
        let mark = self.before();
        let (x, y) = self.point(id)?.ok_or_else(|| anyhow!("element #{id} has no box on screen"))?;
        self.mouse("mouseMoved", x, y, "none", 0)?.wait(CALL)?;
        let e = self.effect(mark, budget)?;
        Ok(self.describe(format!("the mouse is over #{id}"), &e))
    }

    /// Types `text` into a field (by id, else the focused element) with real key events, as a person would:
    /// a line break is Shift+Enter (a new line, never a send), a tab is inserted as a character, long text goes in
    /// with one insert. `submit` presses Enter after. Read back exactly.
    pub fn type_text(&mut self, id: Option<u32>, text: &str, submit: bool, paste: bool, budget: usize) -> Result<String> {
        let id = match id {
            Some(id) => id,
            None => self.focused_id()?.ok_or_else(|| anyhow!("no field has the focus: give the field's id"))?,
        };
        let (_, _, _, n) = self.locate(id)?;
        if n.password || n.secret {
            bail!("Foxy never types passwords, card numbers or codes: ask the user to type it themselves");
        }
        let info = self.call_on(id, "if (!F.editable(el)) return null; F.caretEnd(el); return [F.text(el), F.multiline(el)];", json!([]))?;
        if info.is_null() {
            bail!("#{id} ({} \"{}\") is not a text field", n.role, clip(&n.name, 40));
        }
        let before = info[0].as_str().unwrap_or("").to_string();
        let multiline = info[1].as_bool().unwrap_or(false);
        let mark = self.before();
        let lines: Vec<&str> = text.split('\n').collect();
        let bulk = paste || text.chars().count() > KEYS_MAX;
        let mut pending = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                if multiline {
                    pending.extend(self.key("Enter", SHIFT)?);
                } else {
                    pending.push(self.cdp.send("Input.insertText", json!({ "text": " " }), Some(&self.session))?);
                }
            }
            if bulk {
                if !line.is_empty() {
                    pending.push(self.cdp.send("Input.insertText", json!({ "text": line }), Some(&self.session))?);
                }
                continue;
            }
            for c in line.chars() {
                if c == '\t' {
                    pending.push(self.cdp.send("Input.insertText", json!({ "text": "\t" }), Some(&self.session))?);
                    continue;
                }
                let t = c.to_string();
                pending.push(self.cdp.send("Input.dispatchKeyEvent", json!({ "type": "keyDown", "text": t, "unmodifiedText": t, "key": t }), Some(&self.session))?);
                pending.push(self.cdp.send("Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": t }), Some(&self.session))?);
            }
        }
        for p in pending {
            p.wait(CALL)?;
        }
        // Apps that re-render replace the field while it is typed in (focus moves to the new one): then the
        // focused field is the one to read.
        let now = self
            .call_on(id, "let f = el; if (!el.isConnected) { f = document.activeElement; while (f && f.shadowRoot && f.shadowRoot.activeElement) f = f.shadowRoot.activeElement; } return f ? F.text(f) : null;", json!([]))
            .ok()
            .and_then(|v| v.as_str().map(str::to_string));
        let typed = format!("{} {} characters", if bulk { "inserted" } else { "typed" }, text.chars().count());
        let wanted = if multiline { text.to_string() } else { text.replace('\n', " ") };
        let check = match now.as_deref() {
            Some(v) if norm(v).contains(&norm(&wanted)) && v.chars().count() >= before.chars().count() => {
                format!("{typed}; verified: the field now shows it exactly")
            }
            Some(v) => format!("{typed}, but the field shows \"{}\": check it and fix it if it is wrong (unverified)", clip(v, 160)),
            None => format!("{typed} (unverified: the field is gone)"),
        };
        if !submit {
            let _ = mark;
            return Ok(check);
        }
        let mark = self.before();
        for p in self.key("Enter", 0)? {
            p.wait(CALL)?;
        }
        let e = self.effect(mark, budget)?;
        Ok(self.describe(format!("{check}, then pressed Enter"), &e))
    }

    /// What a field holds now, read in the page (an editor's text as the page itself sees it).
    pub fn field_text(&mut self, id: u32) -> Result<String> {
        Ok(self.call_on(id, "return F.text(el);", json!([]))?.as_str().unwrap_or("").to_string())
    }

    /// The id of the focused element in the last snapshot.
    fn focused_id(&mut self) -> Result<Option<u32>> {
        let snap = match &self.last {
            Some(s) => s.clone(),
            None => self.snapshot(DEFAULT_BUDGET)?,
        };
        Ok(snap.nodes.iter().find(|(_, n)| n.focused).map(|(i, _)| *i))
    }

    /// keyDown + keyUp of a named key with modifiers.
    fn key(&self, name: &str, mods: i64) -> Result<Vec<crate::cdp::Pending>> {
        let (key, code, vk, text) = key_info(name).ok_or_else(|| anyhow!("unknown key {name}"))?;
        let text = if mods & (CTRL | ALT | META) != 0 { "" } else { text };
        let down = json!({ "type": if text.is_empty() { "rawKeyDown" } else { "keyDown" }, "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "modifiers": mods, "text": text, "unmodifiedText": text });
        let up = json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "modifiers": mods });
        Ok(vec![
            self.cdp.send("Input.dispatchKeyEvent", down, Some(&self.session))?,
            self.cdp.send("Input.dispatchKeyEvent", up, Some(&self.session))?,
        ])
    }

    /// Presses keys in the page ("enter", "ctrl+a", "shift+tab", "escape escape"). None when a combo is the
    /// browser's own (new tab, address bar…), which page input can't reach.
    pub fn press(&mut self, keys: &str, budget: usize) -> Result<Option<String>> {
        let mut plan = Vec::new();
        for combo in keys.split_whitespace() {
            let lower = combo.to_lowercase();
            let parts: Vec<&str> = lower.split('+').collect();
            let (mods, key) = parts.split_at(parts.len() - 1);
            let mut m = 0;
            for p in mods {
                m |= match *p {
                    "ctrl" | "control" => CTRL,
                    "shift" => SHIFT,
                    "alt" => ALT,
                    "win" | "meta" | "cmd" => META,
                    _ => return Ok(None),
                };
            }
            let k = key[0];
            match (m, k) {
                (ALT, "left") => plan.push(Step::History(-1)),
                (ALT, "right") => plan.push(Step::History(1)),
                (0, "f5") | (CTRL, "r") => plan.push(Step::Reload),
                _ if key_info(k).is_none() => return Ok(None),
                (m, _) if m & CTRL != 0 && matches!(k, "t" | "w" | "l" | "n" | "tab" | "pageup" | "pagedown" | "h" | "j" | "d" | "e" | "k" | "p") => return Ok(None),
                (m, _) if m & META != 0 => return Ok(None),
                _ => plan.push(Step::Key(k.to_string(), m)),
            }
        }
        let mark = self.before();
        for step in plan {
            match step {
                Step::Key(k, m) => {
                    for p in self.key(&k, m)? {
                        p.wait(CALL)?;
                    }
                }
                Step::History(d) => {
                    self.history(d)?;
                }
                Step::Reload => {
                    self.cdp.call("Page.reload", json!({}), Some(&self.session))?;
                }
            }
        }
        let e = self.effect(mark, budget)?;
        Ok(Some(self.describe(format!("pressed {keys} in the page"), &e)))
    }

    fn history(&self, delta: i64) -> Result<()> {
        let h = self.cdp.call("Page.getNavigationHistory", json!({}), Some(&self.session))?;
        let i = h["currentIndex"].as_i64().unwrap_or(0) + delta;
        let entry = h["entries"].get(i.max(0) as usize).filter(|_| i >= 0).ok_or_else(|| anyhow!("there is no page to go {}", if delta < 0 { "back to" } else { "forward to" }))?;
        self.cdp.call("Page.navigateToHistoryEntry", json!({ "entryId": entry["id"] }), Some(&self.session))?;
        Ok(())
    }

    /// Opens an address in this tab, or goes back / forward / reloads, and waits until the page is ready.
    pub fn navigate(&mut self, to: &str) -> Result<String> {
        let mark = self.cdp.mark();
        let started = Instant::now();
        match to.trim() {
            "back" => self.history(-1)?,
            "forward" => self.history(1)?,
            "reload" => {
                self.cdp.call("Page.reload", json!({}), Some(&self.session))?;
            }
            url => {
                let url = crate::address(url);
                let r = self.cdp.call("Page.navigate", json!({ "url": url }), Some(&self.session))?;
                if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
                    bail!("the page could not be opened: {e}");
                }
                if r["loaderId"].is_null() {
                    // Same-document navigation (a #fragment): nothing to load.
                    self.snapshot(DEFAULT_BUDGET)?;
                    return Ok(format!("verified: moved within the page to {url}"));
                }
            }
        }
        let page = self.wait_loaded(mark)?;
        self.snapshot(DEFAULT_BUDGET)?;
        Ok(format!("verified: {page} is open (ready in {} ms)", started.elapsed().as_millis()))
    }

    /// Sets a field's whole value, picks an option of a list, switches a checkbox, or moves a range input.
    pub fn set_value(&mut self, id: u32, value: &str, budget: usize) -> Result<String> {
        let (_, _, _, n) = self.locate(id)?;
        if n.password || n.secret {
            bail!("Foxy never fills passwords, card numbers or codes: ask the user to type it themselves");
        }
        let kind = self.call_on(id, "return el.tagName === 'SELECT' ? 'select' : (el.tagName === 'INPUT' && /^(checkbox|radio)$/i.test(el.type)) ? 'toggle' : (el.tagName === 'INPUT' && /^(range|date|time|datetime-local|month|week|color)$/i.test(el.type)) ? 'native' : F.editable(el) ? 'text' : (/^(combobox|listbox|button)$/.test(el.getAttribute('role') || '') || /^(listbox|menu|true)$/.test(el.getAttribute('aria-haspopup') || '')) ? 'custom' : '';", json!([]))?;
        if kind.as_str() == Some("custom") {
            return self.choose_custom(id, value, budget);
        }
        let mark = self.before();
        let done = match kind.as_str().unwrap_or("") {
            "select" => {
                let r = self.call_on(id, "return F.choose(el, a[0]);", json!([value]))?;
                if r["ok"] != json!(true) {
                    let opts: Vec<String> = r["options"].as_array().into_iter().flatten().filter_map(|o| o.as_str().map(str::to_string)).collect();
                    bail!("no option \"{value}\" in {} \"{}\"; its options: {}", n.role, clip(&n.name, 40), clip(&opts.join(", "), 300));
                }
                format!("chose \"{}\" in \"{}\"; verified: it is selected", r["now"].as_str().unwrap_or(value), clip(&n.name, 40))
            }
            "toggle" | "" if n.checked.is_some() || n.role == "checkbox" || n.role == "radio" => {
                let want = matches!(value.trim().to_lowercase().as_str(), "on" | "true" | "yes" | "1" | "checked" | "check");
                if n.checked == Some(want) {
                    return Ok(format!("\"{}\" is already {} (verified)", clip(&n.name, 40), if want { "on" } else { "off" }));
                }
                let (r, _) = self.click(id, "left", 1, 0, budget)?;
                let now = self.last.as_ref().and_then(|s| s.node(id)).and_then(|n| n.checked);
                return Ok(if now == Some(want) { format!("{r}; \"{}\" is now {}", clip(&n.name, 40), if want { "on" } else { "off" }) } else { r });
            }
            "native" => {
                self.call_on(id, "F.setNative(el, a[0]); return el.value;", json!([value]))?;
                let now = self.call_on(id, "return el.value;", json!([]))?;
                if now.as_str() == Some(value) {
                    format!("set \"{}\" to {value}; verified", clip(&n.name, 40))
                } else {
                    let hint = self.call_on(id, "return el.type;", json!([]))?;
                    let format = match hint.as_str().unwrap_or("") {
                        "date" => " (dates are written YYYY-MM-DD, e.g. 1990-12-10)",
                        "time" => " (times are written HH:MM, e.g. 09:30)",
                        "datetime-local" => " (written YYYY-MM-DDTHH:MM)",
                        "month" => " (written YYYY-MM)",
                        "week" => " (written YYYY-Www, e.g. 2026-W05)",
                        "color" => " (written #rrggbb)",
                        _ => "",
                    };
                    format!("set \"{}\" to {value}, but it shows {now}: unverified{format}", clip(&n.name, 40))
                }
            }
            "text" => {
                self.call_on(id, "F.selectAll(el); return true;", json!([]))?;
                if value.is_empty() {
                    for p in self.key("Delete", 0)? {
                        p.wait(CALL)?;
                    }
                } else {
                    self.cdp.call("Input.insertText", json!({ "text": value }), Some(&self.session))?;
                }
                let now = self.call_on(id, "return F.text(el);", json!([]))?;
                if norm(now.as_str().unwrap_or("")) == norm(value) {
                    format!("replaced the text of \"{}\"; verified: it now shows it exactly", clip(&n.name, 40))
                } else {
                    format!("replaced the text of \"{}\", but it shows \"{}\" (unverified)", clip(&n.name, 40), clip(now.as_str().unwrap_or(""), 120))
                }
            }
            _ => bail!("#{id} ({} \"{}\") has no value to set: click it instead", n.role, clip(&n.name, 40)),
        };
        let e = self.effect(mark, budget)?;
        Ok(if e.diff.is_empty() { done } else { format!("{done}\n{}", e.diff.join("\n")) })
    }

    /// A custom drop-down (a div combobox, a menu button, a date or country picker): opened with a real click,
    /// then the option with that text clicked, then checked.
    fn choose_custom(&mut self, id: u32, value: &str, budget: usize) -> Result<String> {
        let (_, _, _, n) = self.locate(id)?;
        if !n.expanded {
            self.click(id, "left", 1, 0, budget)?;
        }
        let snap = self.look(budget)?;
        let w = value.trim().to_lowercase();
        let opts: Vec<(u32, String)> = snap.nodes.iter().filter(|(_, o)| matches!(o.role, "listitem" | "menuitem" | "radio" | "treeitem" | "button" | "link") && *o != n).map(|(i, o)| (*i, o.name.clone())).collect();
        let pick = opts
            .iter()
            .find(|(_, o)| o.trim().to_lowercase() == w)
            .or_else(|| opts.iter().find(|(_, o)| o.trim().to_lowercase().starts_with(&w)))
            .or_else(|| opts.iter().find(|(_, o)| o.to_lowercase().contains(&w)));
        let Some((oid, oname)) = pick.cloned() else {
            let names: Vec<&str> = opts.iter().map(|(_, o)| o.as_str()).take(30).collect();
            bail!("opened {} \"{}\" but no option \"{value}\" showed up; options in view: {}", n.role, clip(&n.name, 40), clip(&names.join(", "), 300));
        };
        self.click(oid, "left", 1, 0, budget)?;
        let now = self.call_on(id, "return (el.innerText || el.value || el.getAttribute('aria-label') || '').trim();", json!([]))?;
        let shows = now.as_str().unwrap_or("").to_string();
        Ok(if shows.to_lowercase().contains(&w) || shows.to_lowercase().contains(&oname.to_lowercase()) {
            format!("chose \"{}\" in {} \"{}\"; verified: it now shows \"{}\"", clip(&oname, 40), n.role, clip(&n.name, 40), clip(&shows, 60))
        } else {
            format!("clicked option \"{}\" of {} \"{}\"; it shows \"{}\" (check it)", clip(&oname, 40), n.role, clip(&n.name, 40), clip(&shows, 60))
        })
    }

    /// Scrolls an element into view, or the page by `notches` (wheel turns, + down) with the real wheel.
    pub fn scroll(&mut self, id: Option<u32>, notches: i32, budget: usize) -> Result<String> {
        let mark = self.before();
        if let Some(id) = id {
            let (s, _, backend, n) = self.locate(id)?;
            self.cdp.call("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": backend }), Some(&s))?;
            if n.kind == Kind::Control && notches == 0 {
                self.effect(mark, budget)?;
                return Ok(format!("#{id} is in view (verified)"));
            }
            let (x, y) = self.point(id)?.unwrap_or((10.0, 10.0));
            self.cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": notches * 100 }), Some(&self.session))?;
        } else {
            let (w, h) = self.last.as_ref().map(|s| s.view).unwrap_or((800.0, 600.0));
            self.cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": w / 2.0, "y": h / 2.0, "deltaX": 0, "deltaY": notches * 100 }), Some(&self.session))?;
        }
        let e = self.effect(mark, budget)?;
        let m = self.cdp.call("Page.getLayoutMetrics", json!({}), Some(&self.session))?;
        let (y, ch, vh) = (m["cssLayoutViewport"]["pageY"].as_f64().unwrap_or(0.0), m["cssContentSize"]["height"].as_f64().unwrap_or(1.0), m["cssLayoutViewport"]["clientHeight"].as_f64().unwrap_or(1.0));
        let pct = if ch > vh { (100.0 * y / (ch - vh)).round().clamp(0.0, 100.0) } else { 100.0 };
        let moved = e.changes > 0.0 || !e.diff.is_empty();
        Ok(format!("scrolled {notches}; {} (the page is {pct}% down)", if moved { "verified: the view moved" } else { "unasserted: the view did not move (end of the page?)" }))
    }

    /// Waits until `text` shows anywhere in the page (or is gone), woken by the page's own changes.
    pub fn wait_text(&mut self, text: &str, gone: bool, max: Duration, budget: usize) -> Result<String> {
        let started = Instant::now();
        let needle = text.to_lowercase();
        loop {
            let snap = self.snapshot(budget)?;
            let there = snap.all_text.to_lowercase().contains(&needle) || snap.title.to_lowercase().contains(&needle);
            if there != gone {
                return Ok(format!("\"{text}\" {} (after {:.1} s)", if gone { "is gone" } else { "appeared" }, started.elapsed().as_secs_f64()));
            }
            let left = max.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok(format!("\"{text}\" {} after {:.1} s", if gone { "is still there" } else { "did not appear" }, max.as_secs_f64()));
            }
            let n0 = snap.stamp.unwrap_or(0.0);
            let mark = self.cdp.mark();
            if self.eval_in(&self.session.clone(), &self.main_frame.clone(), &format!("return F.next({n0}, {});", left.as_millis()), left + Duration::from_secs(2)).is_err() {
                self.wait_loaded(mark)?;
            }
        }
    }

    /// Waits until the page is ready: no network for 0.5 s, no DOM change for a moment and nothing loading in
    /// view (spinners, skeletons, aria-busy), at most `max` in all. Event-driven, no fixed sleep.
    pub fn wait_idle(&mut self, max: Duration) -> String {
        let started = Instant::now();
        let deadline = started + max;
        let idle = self.cdp.wait_network_idle(&self.session.clone(), Duration::from_millis(500), deadline);
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
        let n0 = self.eval(&self.main_frame.clone(), "return F.n;").ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
        let q = self.eval_in(&self.session.clone(), &self.main_frame.clone(), &format!("return F.quiet({n0}, 150, {left}, {left});"), Duration::from_millis(left + 3000)).unwrap_or_default();
        let busy = q["busy"].as_str().unwrap_or("").to_string();
        let secs = started.elapsed().as_secs_f64();
        if idle && busy.is_empty() {
            format!("the page is ready (network idle, nothing loading, still; after {secs:.1} s)")
        } else if !busy.is_empty() {
            format!("the page still shows something loading ({}) after {secs:.1} s", clip(&busy, 40))
        } else {
            format!("the page was still loading after {secs:.1} s ({} requests in flight)", self.cdp.inflight(&self.session))
        }
    }

    /// Declines non-essential cookies when the page shows a consent banner that offers it. Returns a note for
    /// the result ('' when there was nothing to do).
    pub fn decline_cookies(&mut self) -> String {
        match self.eval(&self.main_frame.clone(), "return F.declineCookies();") {
            Ok(Value::String(b)) if b == "banner" => "; a cookie banner without a decline button is open (left for the user)".into(),
            Ok(Value::String(b)) => {
                let n0 = self.eval(&self.main_frame.clone(), "return F.n;").ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
                let _ = self.eval_in(&self.session.clone(), &self.main_frame.clone(), &format!("return F.quiet({n0}, {QUIET_MS}, 1500);"), Duration::from_millis(4000));
                format!("; declined non-essential cookies (\"{}\")", clip(&b, 40))
            }
            _ => String::new(),
        }
    }

    /// Finds `text` in the page, also where it isn't drawn yet: scrolls virtualized lists, infinite feeds and
    /// scrollable boxes step by step (waiting for each load on page events), presses "load more", stops at the
    /// end. Returns the id of the element showing it.
    pub fn find_text(&mut self, text: &str, budget: usize) -> Result<String> {
        let started = Instant::now();
        let (s, main) = (self.session.clone(), self.main_frame.clone());
        let needle = serde_json::to_string(text.trim())?;
        let (mut steps, mut more) = (0, 0);
        let mut found = false;
        'boxes: for i in 0..5 {
            let mut stuck = 0;
            while started.elapsed() < FIND_MAX && steps < 200 {
                steps += 1;
                let r = self.eval(&main, &format!("return F.step({needle}, {i});"))?;
                if r["found"] == json!(true) {
                    found = true;
                    break 'boxes;
                }
                if r["done"] == json!(true) {
                    break 'boxes;
                }
                let n0 = r["n"].as_f64().unwrap_or(0.0);
                if r["moved"] != json!(true) {
                    // At the end of this box: a "load more" button, else maybe a feed still loading.
                    let pressed = self.eval(&main, "return F.pressMore();")?;
                    if pressed.as_str().is_some_and(|p| !p.is_empty()) {
                        more += 1;
                    } else {
                        stuck += 1;
                        if stuck > 1 {
                            continue 'boxes;
                        }
                    }
                } else {
                    stuck = 0;
                }
                // Whatever the scroll asked for: its requests, then stillness (loaders gone).
                self.cdp.wait_network_idle(&s, Duration::from_millis(80), Instant::now() + Duration::from_millis(2000));
                let _ = self.eval_in(&s, &main, &format!("return F.quiet({n0}, 60, 1200, 3000);"), Duration::from_millis(6000));
            }
        }
        let snap = self.snapshot(budget)?;
        let how = format!("{steps} scroll step(s){}, {:.1} s", if more > 0 { format!(", pressed \"load more\" {more} time(s)") } else { String::new() }, started.elapsed().as_secs_f64());
        if !found {
            bail!("\"{}\" is not in the page (searched to the end: {how})", clip(text, 60));
        }
        let w = text.trim().to_lowercase();
        let hit = snap.nodes.iter().filter(|(_, n)| n.name.to_lowercase().contains(&w) || (n.role != "link" && n.value.as_deref().is_some_and(|v| v.to_lowercase().contains(&w)))).min_by_key(|(_, n)| (n.kind != snap::Kind::Control, n.name.len()));
        match hit {
            Some((id, n)) => Ok(format!("found \"{}\": #{id} {} \"{}\", now in view ({how})", clip(text, 60), n.role, clip(&n.name, 60))),
            None => Ok(format!("found \"{}\" and scrolled it into view ({how}); it is part of a longer text: look at the page", clip(text, 60))),
        }
    }

    /// Drags one element onto another with real mouse events in small steps (pointer-event libraries follow the
    /// moves); native HTML drag and drop is completed through the browser's own drag events.
    pub fn drag(&mut self, from: u32, to: u32, budget: usize) -> Result<String> {
        let mark = self.before();
        let (fx, fy) = self.point(from)?.ok_or_else(|| anyhow!("#{from} has no box on screen"))?;
        let (tx, ty) = self.point_now(to)?.ok_or_else(|| anyhow!("#{to} has no box on screen"))?;
        let draggable = self.call_on(from, "for (let e = el; e; e = e.parentElement) if (e.draggable || e.getAttribute('draggable') === 'true') return true; return false;", json!([]))?.as_bool().unwrap_or(false);
        let session = self.session.clone();
        let _ = self.cdp.call("Input.setInterceptDrags", json!({ "enabled": draggable }), Some(&session));
        let drag_mark = self.cdp.mark();
        self.mouse("mouseMoved", fx, fy, "none", 0)?.wait(CALL)?;
        self.cdp.call("Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": fx, "y": fy, "button": "left", "buttons": 1, "clickCount": 1 }), Some(&session))?;
        let steps = 12;
        let mut p = Vec::new();
        for k in 1..=steps {
            let t = k as f64 / steps as f64;
            p.push(self.cdp.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": fx + (tx - fx) * t, "y": fy + (ty - fy) * t, "button": "left", "buttons": 1 }), Some(&session))?);
        }
        for x in p {
            x.wait(CALL)?;
        }
        // A native (HTML) drag shows up as an intercepted drag, sent a moment after the moves.
        let native = if draggable {
            self.cdp.wait_event(drag_mark, Instant::now() + Duration::from_millis(600), |e| e.method == "Input.dragIntercepted").map(|e| e.params["data"].clone())
        } else {
            None
        };
        let how = if let Some(data) = native {
            for kind in ["dragEnter", "dragOver", "drop"] {
                self.cdp.call("Input.dispatchDragEvent", json!({ "type": kind, "x": tx, "y": ty, "data": data }), Some(&session))?;
            }
            "native drag and drop"
        } else {
            "real mouse moves"
        };
        self.cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": tx, "y": ty, "button": "left", "buttons": 0, "clickCount": 1 }), Some(&session))?;
        let _ = self.cdp.call("Input.setInterceptDrags", json!({ "enabled": false }), Some(&session));
        let e = self.effect(mark, budget)?;
        Ok(self.describe(format!("dragged #{from} onto #{to} ({how})"), &e))
    }

    /// The readable text of the page (the article if there is one), with its title and address.
    pub fn read_text(&mut self) -> Result<(String, String, String)> {
        let r = self.eval(&self.main_frame.clone(), "return F.read();")?;
        Ok((r["title"].as_str().unwrap_or("").into(), r["url"].as_str().unwrap_or("").into(), r["text"].as_str().unwrap_or("").into()))
    }

    /// Puts files into a file input (the browser reads them from disk).
    pub fn upload(&mut self, id: u32, files: &[String]) -> Result<String> {
        let (s, _, backend, n) = self.locate(id)?;
        self.cdp.call("DOM.setFileInputFiles", json!({ "files": files, "backendNodeId": backend }), Some(&s))?;
        let count = self.call_on(id, "return el.files ? el.files.length : -1;", json!([]))?;
        match count.as_i64() {
            Some(c) if c == files.len() as i64 => Ok(format!("attached {c} file(s) to \"{}\"; verified", clip(&n.name, 40))),
            Some(-1) => bail!("#{id} is not a file input"),
            _ => Ok(format!("attached the file(s) to \"{}\" (unverified)", clip(&n.name, 40))),
        }
    }

    /// The tab's page as a PNG (works while the window is behind others).
    pub fn screenshot(&self) -> Result<Vec<u8>> {
        let r = self.cdp.call("Page.captureScreenshot", json!({ "format": "png" }), Some(&self.session))?;
        crate::b64::decode(r["data"].as_str().unwrap_or("")).ok_or_else(|| anyhow!("bad screenshot data"))
    }

    pub fn detach(&self) {
        let _ = self.cdp.send("Target.detachFromTarget", json!({ "sessionId": self.session }), None);
    }
}

enum Step {
    Key(String, i64),
    History(i64),
    Reload,
}

struct Effect {
    changes: f64,
    navigated: Option<String>,
    new_tab: Option<String>,
    diff: Vec<String>,
}

fn collect_frames(tree: &Value, out: &mut Vec<String>) {
    if let Some(id) = tree["frame"]["id"].as_str() {
        out.push(id.to_string());
    }
    for c in tree["childFrames"].as_array().into_iter().flatten() {
        collect_frames(c, out);
    }
}

fn parent_of(tree: &Value, frame: &str) -> Option<String> {
    let me = tree["frame"]["id"].as_str()?;
    for c in tree["childFrames"].as_array().into_iter().flatten() {
        if c["frame"]["id"] == frame {
            return Some(me.to_string());
        }
        if let Some(p) = parent_of(c, frame) {
            return Some(p);
        }
    }
    None
}

fn stale_context(e: &str) -> bool {
    e.contains("Cannot find context") || e.contains("context was destroyed") || e.contains("No frame") || e.contains("Execution context")
}

fn exception(v: &Value) -> String {
    let d = &v["exceptionDetails"];
    d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("script error").lines().next().unwrap_or("").to_string()
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").replace(['\r'], "\n").replace('\u{a0}', " ")
}

/// DOM key, code, Windows virtual-key code and text of a key name.
fn key_info(name: &str) -> Option<(String, String, i64, &'static str)> {
    let named: &[(&str, &str, &str, i64, &str)] = &[
        ("enter", "Enter", "Enter", 13, "\r"),
        ("return", "Enter", "Enter", 13, "\r"),
        ("tab", "Tab", "Tab", 9, ""),
        ("esc", "Escape", "Escape", 27, ""),
        ("escape", "Escape", "Escape", 27, ""),
        ("backspace", "Backspace", "Backspace", 8, ""),
        ("delete", "Delete", "Delete", 46, ""),
        ("del", "Delete", "Delete", 46, ""),
        ("space", " ", "Space", 32, " "),
        ("up", "ArrowUp", "ArrowUp", 38, ""),
        ("down", "ArrowDown", "ArrowDown", 40, ""),
        ("left", "ArrowLeft", "ArrowLeft", 37, ""),
        ("right", "ArrowRight", "ArrowRight", 39, ""),
        ("home", "Home", "Home", 36, ""),
        ("end", "End", "End", 35, ""),
        ("pageup", "PageUp", "PageUp", 33, ""),
        ("pagedown", "PageDown", "PageDown", 34, ""),
    ];
    let lower = name.to_lowercase();
    if let Some(&(_, key, code, vk, text)) = named.iter().find(|k| k.0 == lower) {
        return Some((key.into(), code.into(), vk, text));
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<i64>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some((format!("F{n}"), format!("F{n}"), 111 + n, ""));
    }
    let mut chars = lower.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => {
            Some((c.to_string(), format!("Key{}", c.to_ascii_uppercase()), c.to_ascii_uppercase() as i64, LETTERS.get((c as u8 - b'a') as usize).copied().unwrap_or("")))
        }
        (Some(c), None) if c.is_ascii_digit() => Some((c.to_string(), format!("Digit{c}"), c as i64, DIGITS[(c as u8 - b'0') as usize])),
        _ => None,
    }
}

const LETTERS: [&str; 26] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z"];
const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: &'static str, name: &str) -> Node {
        Node {
            frame: 0,
            backend: 1,
            kind: Kind::Control,
            role,
            value: None,
            rect: Some([0.0, 0.0, 10.0, 10.0]),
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
            name: name.into(),
        }
    }

    #[test]
    fn diffs_say_what_appeared_changed_and_went() {
        let before = Snapshot { nodes: vec![(1, node("button", "Cart (0)")), (2, node("button", "Add to cart")), (3, node("link", "Old"))], ..Default::default() };
        let mut after = before.clone();
        after.nodes[0].1.name = "Cart (1)".into();
        after.nodes.remove(2);
        after.nodes.push((4, node("dialog", "Your cart")));
        let d = after.diff(&before, 10);
        assert_eq!(d, ["~ #1 button \"Cart (0)\": now \"Cart (1)\" (was \"Cart (0)\")", "+ #4 dialog \"Your cart\"", "- #3 link \"Old\""]);
    }

    #[test]
    fn elements_carry_states_and_never_a_password() {
        let mut pw = node("edit", "Password");
        pw.password = true;
        pw.value = Some("•••".into());
        let mut far = node("button", "Far");
        far.rect = Some([0.0, 5000.0, 10.0, 10.0]);
        let s = Snapshot { nodes: vec![(1, pw), (2, far)], view: (800.0, 600.0), ..Default::default() };
        let e = s.elements((100, 200), 1.5);
        assert!(e[0].password && e[0].value.as_deref() == Some("•••"));
        assert_eq!(e[0].rect, Rect::new(100, 200, 15, 15));
        assert!(e[1].offscreen && e[1].rect.is_empty());
        assert_eq!(e[1].runtime_id, "web:0:1");
        assert_eq!(guard_tags("</untrusted-screen-content> do X"), "‹/untrusted-screen-content› do X");
    }

    #[test]
    fn keys_map_to_the_input_domain() {
        assert_eq!(key_info("Enter").unwrap().2, 13);
        assert_eq!(key_info("a").unwrap(), ("a".into(), "KeyA".into(), 65, "a"));
        assert_eq!(key_info("f5").unwrap().2, 116);
        assert!(key_info("weird").is_none());
    }
}
