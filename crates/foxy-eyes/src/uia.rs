//! UI Automation snapshots of one window, read in a single cross-process call.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use foxy_core::{Element, Level, Scene};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_R8, VariantClear};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationElement3,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationRangeValuePattern, IUIAutomationScrollItemPattern, IUIAutomationScrollPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    ScrollAmount_NoAmount, ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement, TextPatternRangeEndpoint_End,
    TextPatternRangeEndpoint_Start, ToggleState_Off, ToggleState_On, TreeScope_Children, TreeScope_Descendants, TreeScope_Subtree,
    UIA_IsScrollPatternAvailablePropertyId, UIA_LegacyIAccessiblePatternId, UIA_ScrollPatternId,
    UIA_ScrollVerticallyScrollablePropertyId,
    UIA_AriaRolePropertyId, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId,
    UIA_HeadingLevelPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_RangeValueMaximumPropertyId,
    UIA_PATTERN_ID, UIA_RangeValueMinimumPropertyId, UIA_RangeValuePatternId, UIA_RangeValueValuePropertyId,
    UIA_RuntimeIdPropertyId, UIA_ScrollItemPatternId, UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_TextPatternId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetCursorPos, IsHungAppWindow, IsWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETOBJECT,
};
use windows::core::{BOOL, BSTR, Interface};

use crate::act::{Action, Check, value_check};
use crate::com::ensure_com;
use crate::ground::{OCR_ROLE, uncovered};
use crate::ocr::OcrLine;
use crate::roles::{Kind, role};
use crate::select::{
    Candidate, Ids, budget, clean_name, collapse_tabs, is_browser, keep, repeats_parent, scrolled_away, to_element,
};
use crate::win::{WindowInfo, class_name, hwnd, list_windows, target_window, virtual_screen, window_info};

/// UIA's root object id for `WM_GETOBJECT`; asking for it switches Chromium's accessibility tree on.
const UIA_ROOT_OBJECT_ID: isize = -25;
/// Other windows listed in a scene.
const MAX_OTHER_WINDOWS: usize = 14;
/// Guards against pathological trees.
const MAX_DEPTH: usize = 64;
const MAX_VISITED: usize = 20_000;
/// Chromium may switch its accessibility tree off again when nobody seems to use it: nudge each widget again
/// after this long.
const RENUDGE_AFTER: Duration = Duration::from_secs(5);
/// After waking a Chromium widget for the first time, how long to wait at most for its web page to show up.
const WAKE_WAIT: Duration = Duration::from_millis(600);
/// UIA's "don't scroll this axis" value for `SetScrollPercent`.
const NO_SCROLL: f64 = -1.0;
/// Small scroll steps (lines) per wheel notch, as Windows scrolls by default.
const LINES_PER_NOTCH: i32 = 3;
/// UIA `HeadingLevel_None`; levels 1-9 are the next ids.
const HEADING_LEVEL_NONE: i32 = 80050;

/// What [`Eyes::insert_text`] found after setting the field's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inserted {
    /// The field now holds exactly the text with the new part inserted.
    Done,
    /// The field still holds its old text: nothing happened, another way may be tried safely.
    Unchanged,
    /// The field holds something else (the app reformatted or partly refused it): this text.
    Other(String),
}

/// Options for [`Eyes::snapshot`].
#[derive(Clone, Copy, Debug)]
pub struct SnapshotOptions {
    /// Most elements listed in the scene; the rest are counted in `Scene::omitted`.
    pub max_elements: usize,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        SnapshotOptions { max_elements: 160 }
    }
}

/// Foxy's eyes: owns the UI Automation client and keeps element ids stable between snapshots.
///
/// Not `Send`: create it and use it on one (worker, not UI) thread.
pub struct Eyes {
    automation: IUIAutomation,
    request: IUIAutomationCacheRequest,
    ids: Ids,
    revision: u64,
    /// Chromium render widgets already asked for their accessibility tree, and when.
    nudged: HashMap<isize, Instant>,
    /// The window of the latest snapshot: element actions look for the element there.
    window: isize,
    /// Fold a browser's many background tabs into one note line (on by default).
    collapse_tabs: bool,
}

impl Eyes {
    /// Creates the UI Automation client with short timeouts, so a hung app can't freeze Foxy.
    pub fn new() -> Result<Eyes> {
        ensure_com();
        // SAFETY: COM is initialised on this thread; the class id names the in-proc UIA client.
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .context("could not create the UI Automation client")?;
        if let Ok(a2) = automation.cast::<IUIAutomation2>() {
            // SAFETY: plain setters on a live interface.
            unsafe {
                let _ = a2.SetTransactionTimeout(2000);
                let _ = a2.SetConnectionTimeout(1000);
            }
        }
        let request = build_request(&automation).context("could not set up the UI Automation cache request")?;
        Ok(Eyes {
            automation,
            request,
            ids: Ids::default(),
            revision: 0,
            nudged: HashMap::new(),
            window: 0,
            collapse_tabs: true,
        })
    }

    /// The UI Automation client (for other readers in this crate, e.g. the menu atlas).
    pub(crate) fn automation(&self) -> &IUIAutomation {
        &self.automation
    }

    /// Whether a browser's background tabs are folded into one note line when there are many (default: yes). Off,
    /// every tab is listed with an id, e.g. to click one.
    pub fn set_collapse_tabs(&mut self, on: bool) {
        self.collapse_tabs = on;
    }

    /// Snapshot of the target window (see [`target_window`]).
    pub fn snapshot(&mut self, opts: &SnapshotOptions) -> Result<Scene> {
        match target_window() {
            Some(w) => self.snapshot_info(w, opts),
            None => Ok(self.note_scene(WindowInfo::default(), "no window is open")),
        }
    }

    /// Snapshot of a specific top-level window.
    pub fn snapshot_window(&mut self, window: isize, opts: &SnapshotOptions) -> Result<Scene> {
        let h = hwnd(window);
        // SAFETY: IsWindow accepts any handle value.
        if !unsafe { IsWindow(Some(h)) }.as_bool() {
            anyhow::bail!("window {window:#x} no longer exists");
        }
        self.snapshot_info(window_info(h), opts)
    }

    fn snapshot_info(&mut self, w: WindowInfo, opts: &SnapshotOptions) -> Result<Scene> {
        let h = hwnd(w.hwnd);
        // SAFETY: IsHungAppWindow accepts any handle value.
        if unsafe { IsHungAppWindow(h) }.as_bool() {
            return Ok(self.note_scene(w, "window is not responding"));
        }
        if w.minimized {
            return Ok(self.note_scene(w, "window is minimized"));
        }
        crate::framework::wake_accessibility(h);
        let woke = self.nudge_chromium(h);
        let mut cands = self.read_tree(h, &w)?;
        // A Chromium page woken just now builds its tree in the background: wait for it rather than showing the
        // model a browser with no page in it.
        let started = Instant::now();
        while woke && !cands.iter().any(|c| c.role == "document") && started.elapsed() < WAKE_WAIT {
            std::thread::sleep(Duration::from_millis(100));
            cands = self.read_tree(h, &w)?;
        }
        self.window = w.hwnd;
        let (mut above, mut below) = (0, 0);
        for c in &cands {
            match scrolled_away(c, &w.rect) {
                -1 => above += 1,
                1 => below += 1,
                _ => {}
            }
        }
        cands.retain(|c| keep(c, &w.rect));
        let tabs_note = if self.collapse_tabs && is_browser(&w.process) { collapse_tabs(&mut cands) } else { None };

        let (picked, omitted) = budget(&cands, opts.max_elements);
        self.ids.begin(w.hwnd);
        let mut elements: Vec<Element> = picked
            .iter()
            .map(|&i| {
                let id = self.ids.id(&cands[i]);
                to_element(&cands[i], id)
            })
            .collect();
        if let Some(note) = tabs_note {
            // A note, not an element: id 0 and no area, so nothing can act on it.
            elements.push(Element { id: 0, role: "note".into(), name: note, enabled: true, hidden: true, ..Default::default() });
        }
        let live: Vec<u32> = elements.iter().map(|e| e.id).collect();
        self.ids.prune(&live);

        let mut scene = self.base_scene(w);
        scene.elements = elements;
        scene.omitted = omitted;
        scene.above = above;
        scene.below = below;
        Ok(scene)
    }

    /// Every element of the window's tree in reading order, in one cross-process call.
    fn read_tree(&self, h: HWND, w: &WindowInfo) -> Result<Vec<Candidate>> {
        // SAFETY: the request was built by this automation object; the handle is a top-level window.
        let root = unsafe { self.automation.ElementFromHandleBuildCache(h, &self.request) }
            .with_context(|| format!("UI Automation could not read \"{}\" ({})", w.title, w.process))?;
        let mut cands = Vec::with_capacity(512);
        let mut visited = 0usize;
        walk(&root, ("", ""), false, 0, &mut visited, &mut cands);
        Ok(cands)
    }

    /// Scene with window info and no tree, e.g. for a hung window.
    fn note_scene(&mut self, w: WindowInfo, note: &str) -> Scene {
        self.ids.begin(w.hwnd);
        let rect = w.rect;
        let mut scene = self.base_scene(w);
        scene.elements.push(Element {
            id: 0,
            role: "note".into(),
            name: note.into(),
            rect,
            enabled: true,
            ..Default::default()
        });
        scene
    }

    fn base_scene(&mut self, w: WindowInfo) -> Scene {
        self.revision += 1;
        let other_windows = list_windows()
            .into_iter()
            .filter(|o| o.hwnd != w.hwnd)
            .take(MAX_OTHER_WINDOWS)
            .map(|o| (o.title, o.process))
            .collect();
        Scene {
            revision: self.revision,
            window_title: w.title,
            process: w.process,
            window_class: w.class,
            window_rect: w.rect,
            elements: Vec::new(),
            other_windows,
            screen: virtual_screen(),
            cursor: cursor_pos(),
            ..Default::default()
        }
    }

    /// Chromium and Electron build their accessibility tree only when asked: ask each render widget, again every
    /// few seconds in case it switched the tree off. True when a widget was asked for the first time.
    fn nudge_chromium(&mut self, top: HWND) -> bool {
        let mut woke = false;
        for child in chromium_widgets(top) {
            let key = child.0 as isize;
            let due = self.nudged.get(&key).is_none_or(|t| t.elapsed() >= RENUDGE_AFTER);
            if due {
                woke |= self.nudged.insert(key, Instant::now()).is_none();
                let mut result = 0usize;
                // SAFETY: WM_GETOBJECT with plain integer arguments; the timeout bounds the wait.
                unsafe {
                    SendMessageTimeoutW(
                        child,
                        WM_GETOBJECT,
                        WPARAM(0),
                        LPARAM(UIA_ROOT_OBJECT_ID),
                        SMTO_ABORTIFHUNG,
                        100,
                        Some(&mut result),
                    );
                }
            }
        }
        if self.nudged.len() > 1024 {
            self.nudged.clear();
        }
        woke
    }

    /// The live UIA element behind an element of the latest scene, found again by its RuntimeId.
    pub(crate) fn live(&self, e: &Element) -> Result<IUIAutomationElement> {
        if e.runtime_id.is_empty() {
            bail!("element #{} can't be found again (it has no UI Automation id)", e.id);
        }
        let condition = runtime_id_variant(&e.runtime_id)
            // SAFETY: plain COM call; the VARIANT is valid for the call and cleared afterwards.
            .and_then(|mut v| {
                let c = unsafe { self.automation.CreatePropertyCondition(UIA_RuntimeIdPropertyId, &v) };
                clear(&mut v);
                c.map_err(Into::into)
            })?;
        // A cache request filtered on the RuntimeId: UI Automation searches inside the app's process in one call,
        // which is far faster than FindFirst asking the app node by node.
        // SAFETY: plain COM calls on live interfaces.
        unsafe {
            let request = self.automation.CreateCacheRequest()?;
            request.SetTreeScope(TreeScope_Subtree)?;
            request.SetTreeFilter(&condition)?;
            let root = self.automation.ElementFromHandleBuildCache(hwnd(self.window), &request)?;
            let found = root.GetCachedChildren().and_then(|c| c.GetElement(0));
            found.map_err(|_| anyhow!("element #{} is no longer on screen", e.id))
        }
    }

    /// Sets a slider, progress-style control or text field to `value` through UI Automation, without the mouse:
    /// a number (also "40%", "2,5" or "1:30" for 90 seconds) for a slider, any text for a field. Returns how.
    pub fn set_value(&self, e: &Element, value: &str) -> Result<String> {
        let el = self.live(e)?;
        // SAFETY: plain COM calls on a live element; patterns are only used when the element provides them.
        unsafe {
            if let Ok(range) = el.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId) {
                let n = parse_number(value).ok_or_else(|| anyhow!("\"{value}\" is not a number for slider #{}", e.id))?;
                range.SetValue(n).map_err(|err| anyhow!("the slider refused the value: {}", err.message()))?;
                return Ok(format!("set #{} to {n}", e.id));
            }
            if let Ok(field) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                field.SetValue(&BSTR::from(value)).map_err(|err| anyhow!("the field refused the value: {}", err.message()))?;
                return Ok(format!("set the text of #{}", e.id));
            }
        }
        bail!("element #{} has no value that can be set", e.id)
    }

    /// Sets the text of the first field with AutomationId `field_id` in `window` and presses the button with
    /// AutomationId `confirm_id` beside it (a child of the field's nearest ancestor that has one), without reading
    /// the rest of the tree: for dialogs whose whole tree is too slow to read (Paint's Edit colours dialog, a WinUI
    /// colour picker, times out). Fails when the field isn't there (yet). Returns the field's value as set.
    pub fn set_field_and_confirm(&self, window: isize, field_id: &str, value: &str, confirm_id: &str) -> Result<String> {
        // SAFETY: plain COM calls on live interfaces; VARIANTs are cleared after use.
        unsafe {
            let root = self.automation.ElementFromHandle(hwnd(window))?;
            let by_id = |id: &str| -> Result<windows::Win32::UI::Accessibility::IUIAutomationCondition> {
                let mut v = VARIANT::from(BSTR::from(id));
                let c = self.automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &v);
                clear(&mut v);
                Ok(c?)
            };
            let field = root.FindFirst(TreeScope_Descendants, &by_id(field_id)?).map_err(|_| anyhow!("no field {field_id} in the window"))?;
            let pattern = field
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .map_err(|_| anyhow!("field {field_id} takes no value"))?;
            pattern.SetValue(&BSTR::from(value)).map_err(|e| anyhow!("field {field_id} refused \"{value}\": {}", e.message()))?;
            let set = String::from_utf16_lossy(&pattern.CurrentValue()?);
            let walker = self.automation.ControlViewWalker()?;
            let confirm = by_id(confirm_id)?;
            let mut at = field;
            for _ in 0..8 {
                let Ok(parent) = walker.GetParentElement(&at) else { break };
                if let Ok(button) = parent.FindFirst(TreeScope_Children, &confirm) {
                    button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?.Invoke()?;
                    return Ok(set);
                }
                at = parent;
            }
            bail!("no {confirm_id} button next to field {field_id}")
        }
    }

    /// The current level of a slider or progress bar, read live.
    pub fn level(&self, e: &Element) -> Result<Option<Level>> {
        let el = self.live(e)?;
        // SAFETY: reading current properties of a live element.
        unsafe {
            let get = |p| el.GetCurrentPropertyValue(p).ok().and_then(|mut v| {
                let n = variant_f64(&v);
                clear(&mut v);
                n
            });
            let (value, min, max) =
                (get(UIA_RangeValueValuePropertyId), get(UIA_RangeValueMinimumPropertyId), get(UIA_RangeValueMaximumPropertyId));
            Ok(match (value, min, max) {
                (Some(value), Some(min), Some(max)) if max > min => Some(Level { value, min, max }),
                _ => None,
            })
        }
    }

    /// Gives an element the keyboard focus through UI Automation (works on hidden elements too).
    pub fn focus(&self, e: &Element) -> Result<()> {
        // SAFETY: plain COM call on a live element.
        unsafe { self.live(e)?.SetFocus() }.map_err(|err| anyhow!("could not focus #{}: {}", e.id, err.message()))
    }

    /// The top-level window of the latest snapshot (0 before the first).
    pub fn window(&self) -> isize {
        self.window
    }

    /// The Win32 window behind an element (classic controls have their own), 0 when it has none.
    pub fn native_window(&self, e: &Element) -> isize {
        // SAFETY: reading a current property of a live element.
        self.live(e).ok().and_then(|el| unsafe { el.CurrentNativeWindowHandle() }.ok()).map_or(0, |h| h.0 as isize)
    }

    /// Activates an element through UI Automation, without the mouse (also for elements with no area on screen):
    /// invoke, else toggle, select, open/close, or its default action. Returns what was done.
    pub fn invoke(&self, e: &Element) -> Result<String> {
        let el = self.live(e)?;
        // SAFETY: plain COM calls on a live element; patterns are only used when the element provides them.
        unsafe {
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                p.Invoke()?;
                return Ok("invoked".into());
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                p.Toggle()?;
                return Ok("toggled".into());
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                p.Select()?;
                return Ok("selected".into());
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                if p.CurrentExpandCollapseState()? == ExpandCollapseState_Collapsed {
                    p.Expand()?;
                    return Ok("expanded".into());
                }
                p.Collapse()?;
                return Ok("collapsed".into());
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                && p.CurrentDefaultAction().is_ok_and(|a| !a.is_empty())
            {
                p.DoDefaultAction()?;
                return Ok("activated".into());
            }
        }
        bail!("element #{} can't be activated without the mouse", e.id)
    }

    /// Types `text` into a field through its UI Automation value, without the mouse, the keyboard or the window in
    /// front: inserted at the caret (replacing the selection) when the field has the keyboard focus and tells where
    /// the caret is, else at the end, like typing after clicking into it. Then reads the value back.
    /// Fails for fields with no settable value (read-only, rich editors).
    pub fn insert_text(&self, e: &Element, text: &str) -> Result<Inserted> {
        let el = self.live(e)?;
        // SAFETY: plain COM calls on a live element; patterns are only used when the element provides them.
        unsafe {
            let field = el
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .map_err(|_| anyhow!("element #{} takes no text value", e.id))?;
            if field.CurrentIsReadOnly().is_ok_and(|r| r.as_bool()) {
                bail!("element #{} is read-only", e.id);
            }
            let old = String::from_utf16_lossy(&field.CurrentValue()?);
            let focused = el.CurrentHasKeyboardFocus().is_ok_and(|f| f.as_bool());
            let caret = if focused { selection_in(&el, &old) } else { None };
            let new = splice(&old, caret, text);
            field.SetValue(&BSTR::from(new.as_str())).map_err(|err| anyhow!("the field refused the text: {}", err.message()))?;
            // Browsers and WinUI update the value they report a little later: wait for a change (at most 500 ms)
            // before calling it unchanged, or a fallback would type the text a second time.
            let started = std::time::Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(25));
                let now = field.CurrentValue().map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
                let verdict = judge(&old, &new, &now);
                if verdict != Inserted::Unchanged || started.elapsed() >= Duration::from_millis(500) {
                    return Ok(verdict);
                }
            }
        }
    }

    /// Scrolls through UI Automation by `notches` wheel notches (positive = down): the scrollable area holding `e`,
    /// or the window's largest one. Returns the vertical position before and after, in percent; an error when
    /// there is nothing UI Automation can scroll.
    pub fn scroll(&self, e: Option<&Element>, notches: i32) -> Result<(f64, f64)> {
        let (area, height) = match e {
            Some(e) => self.scroll_parent(e)?,
            None => self.main_scroll_area()?,
        };
        // SAFETY: plain COM calls on a live element that provides the pattern.
        unsafe {
            let p = area.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)?;
            let before = p.CurrentVerticalScrollPercent()?;
            let step = if notches > 0 { ScrollAmount_SmallIncrement } else { ScrollAmount_SmallDecrement };
            let lines = (0..notches.abs() * LINES_PER_NOTCH).try_for_each(|_| p.Scroll(ScrollAmount_NoAmount, step));
            if lines.is_err() {
                // Some apps (web pages) only take a position: one notch is about 100 px of content.
                let view = p.CurrentVerticalViewSize().unwrap_or(100.0);
                let target = (before + notches as f64 * notch_percent(view, height)).clamp(0.0, 100.0);
                p.SetScrollPercent(NO_SCROLL, target)?;
            }
            let after = p.CurrentVerticalScrollPercent().unwrap_or(before);
            Ok((before, after))
        }
    }

    /// The nearest element holding `e` (or `e` itself) that scrolls vertically, with its height in pixels.
    fn scroll_parent(&self, e: &Element) -> Result<(IUIAutomationElement, i32)> {
        // SAFETY: plain COM calls on live interfaces.
        unsafe {
            let walker = self.automation.ControlViewWalker()?;
            let mut cur = self.live(e)?;
            for _ in 0..24 {
                if let Ok(p) = cur.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                    && p.CurrentVerticallyScrollable().is_ok_and(|v| v.as_bool())
                {
                    let h = cur.CurrentBoundingRectangle().map(|r| r.bottom - r.top).unwrap_or(0);
                    return Ok((cur, h));
                }
                match walker.GetParentElement(&cur) {
                    Ok(parent) => cur = parent,
                    Err(_) => break,
                }
            }
        }
        bail!("nothing around element #{} scrolls through UI Automation", e.id)
    }

    /// The largest vertically scrollable element of the latest snapshot's window, with its height in pixels.
    fn main_scroll_area(&self) -> Result<(IUIAutomationElement, i32)> {
        // SAFETY: plain COM calls on live interfaces; VARIANTs are cleared after use.
        unsafe {
            let mut yes = VARIANT::from(true);
            let scrollable = self.automation.CreatePropertyCondition(UIA_IsScrollPatternAvailablePropertyId, &yes);
            let vertical = self.automation.CreatePropertyCondition(UIA_ScrollVerticallyScrollablePropertyId, &yes);
            clear(&mut yes);
            let condition = self.automation.CreateAndCondition(&scrollable?, &vertical?)?;
            let request = self.automation.CreateCacheRequest()?;
            request.AddProperty(UIA_BoundingRectanglePropertyId)?;
            request.SetTreeScope(TreeScope_Subtree)?;
            request.SetTreeFilter(&condition)?;
            let root = self.automation.ElementFromHandleBuildCache(hwnd(self.window), &request)?;
            let mut best: Option<(IUIAutomationElement, i64, i32)> = None;
            let mut stack = vec![root];
            while let Some(el) = stack.pop() {
                if let Ok(r) = el.CachedBoundingRectangle() {
                    let (w, h) = ((r.right - r.left) as i64, r.bottom - r.top);
                    let is_area = el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId).is_ok();
                    if is_area && w * h as i64 > best.as_ref().map_or(0, |b| b.1) {
                        best = Some((el.clone(), w * h as i64, h));
                    }
                }
                if let Ok(children) = el.GetCachedChildren() {
                    for i in 0..children.Length().unwrap_or(0) {
                        if let Ok(c) = children.GetElement(i) {
                            stack.push(c);
                        }
                    }
                }
                if stack.len() > MAX_VISITED {
                    break;
                }
            }
            best.map(|(el, _, h)| (el, h)).ok_or_else(|| anyhow!("nothing in this window scrolls through UI Automation"))
        }
    }

    /// The whole text of a document (a web page, including what is scrolled out of view), at most `max` characters.
    /// None when the element doesn't expose its text.
    pub fn text(&self, e: &Element, max: usize) -> Result<Option<String>> {
        let el = self.live(e)?;
        // SAFETY: plain COM calls on a live element; the pattern is only used when provided.
        unsafe {
            let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) else { return Ok(None) };
            let text = p.DocumentRange()?.GetText(max.min(i32::MAX as usize) as i32)?;
            Ok(Some(String::from_utf16_lossy(&text)))
        }
    }

    /// Adds the OCR lines the UI Automation tree misses to `scene` (see `ground`), as elements with the role
    /// [`OCR_ROLE`] and their own ids. Call it right after the snapshot it extends, with lines read from the same
    /// window. Returns how many were added.
    pub fn add_ocr(&mut self, scene: &mut Scene, lines: &[OcrLine]) -> usize {
        let new: Vec<Element> = uncovered(scene, lines)
            .into_iter()
            .map(|l| {
                let c = Candidate { role: OCR_ROLE, name: l.text.trim().to_string(), rect: l.rect, enabled: true, ..Default::default() };
                to_element(&c, self.ids.id(&c))
            })
            .collect();
        let added = new.len();
        scene.elements.extend(new);
        added
    }

    /// The accessibility actions element `e` offers right now (see [`Eyes::perform`]).
    pub fn actions(&self, e: &Element) -> Result<Vec<Action>> {
        let el = self.live(e)?;
        let has = |id: UIA_PATTERN_ID| {
            // SAFETY: plain COM call on a live element.
            unsafe { el.GetCurrentPattern(id) }.is_ok_and(|p| !p.as_raw().is_null())
        };
        let expandable = has(UIA_ExpandCollapsePatternId);
        Ok(Action::ALL
            .into_iter()
            .filter(|a| match a {
                Action::Invoke => has(UIA_InvokePatternId),
                Action::Toggle => has(UIA_TogglePatternId),
                Action::Select => has(UIA_SelectionItemPatternId),
                Action::Expand | Action::Collapse => expandable,
                Action::ScrollIntoView => has(UIA_ScrollItemPatternId),
                Action::Focus => e.enabled,
                Action::ContextMenu => el.cast::<IUIAutomationElement3>().is_ok(),
            })
            .collect())
    }

    /// Does `action` on element `e` through UI Automation (no mouse, works on covered or background windows when
    /// the app allows it), then reads the new state back. Returns what was done and how it was checked.
    pub fn perform(&self, e: &Element, action: Action) -> Result<(String, Check)> {
        let el = self.live(e)?;
        let unasserted = || Check::Unverified("accessibility action unasserted".into());
        let missing = || anyhow!("element #{} doesn't support \"{}\"", e.id, action.name());
        // SAFETY: plain COM calls on a live element; each pattern is used only when the element provides it.
        unsafe {
            match action {
                Action::Invoke => {
                    let p = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).map_err(|_| missing())?;
                    p.Invoke()?;
                    Ok(("invoked".into(), unasserted()))
                }
                Action::Toggle => {
                    let p = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).map_err(|_| missing())?;
                    let before = p.CurrentToggleState().ok();
                    p.Toggle()?;
                    let check = match (before, p.CurrentToggleState().ok()) {
                        (Some(b), Some(a)) if a != b => Check::Verified(format!("now {}", toggle_word(a.0))),
                        (_, Some(a)) => Check::Unverified(format!("still {}", toggle_word(a.0))),
                        _ => unasserted(),
                    };
                    Ok(("toggled".into(), check))
                }
                Action::Select => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                        .map_err(|_| missing())?;
                    p.Select()?;
                    let check = match p.CurrentIsSelected() {
                        Ok(b) if b.as_bool() => Check::Verified("now selected".into()),
                        Ok(_) => Check::Unverified("not selected afterwards".into()),
                        Err(_) => unasserted(),
                    };
                    Ok(("selected".into(), check))
                }
                Action::Expand | Action::Collapse => {
                    let p = el
                        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                        .map_err(|_| missing())?;
                    let open = action == Action::Expand;
                    if open { p.Expand()? } else { p.Collapse()? }
                    let want = if open { ExpandCollapseState_Expanded } else { ExpandCollapseState_Collapsed };
                    let check = match p.CurrentExpandCollapseState() {
                        Ok(s) if s == want => Check::Verified(format!("now {}", if open { "expanded" } else { "collapsed" })),
                        Ok(_) => Check::Unverified("its state didn't change (it may open asynchronously)".into()),
                        Err(_) => unasserted(),
                    };
                    Ok((if open { "expanded" } else { "collapsed" }.into(), check))
                }
                Action::ScrollIntoView => {
                    let p = el.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId).map_err(|_| missing())?;
                    p.ScrollIntoView()?;
                    let check = match el.CurrentIsOffscreen() {
                        Ok(off) if !off.as_bool() => Check::Verified("now on screen".into()),
                        Ok(_) => Check::Unverified("still reported off screen".into()),
                        Err(_) => unasserted(),
                    };
                    Ok(("scrolled into view".into(), check))
                }
                Action::Focus => {
                    el.SetFocus().map_err(|err| anyhow!("could not focus #{}: {}", e.id, err.message()))?;
                    let check = match el.CurrentHasKeyboardFocus() {
                        Ok(f) if f.as_bool() => Check::Verified("has keyboard focus".into()),
                        Ok(_) => Check::Unverified("the focus went elsewhere".into()),
                        Err(_) => unasserted(),
                    };
                    Ok(("focused".into(), check))
                }
                Action::ContextMenu => {
                    let el3 = el.cast::<IUIAutomationElement3>().map_err(|_| missing())?;
                    el3.ShowContextMenu()?;
                    Ok(("opened its context menu".into(), unasserted()))
                }
            }
        }
    }

    /// Sets a field's text or a slider's level like [`Eyes::set_value`], then reads it back.
    pub fn set_value_checked(&self, e: &Element, value: &str) -> Result<(String, Check)> {
        let how = self.set_value(e, value)?;
        if let Some(level) = self.level(e).ok().flatten() {
            let wanted = parse_number(value);
            let check = match wanted {
                Some(w) if (level.value - w).abs() <= (level.max - level.min).abs() * 0.01 + 1e-9 => {
                    Check::Verified(format!("level read back: {}", level.value))
                }
                _ => Check::Unverified(format!("the level is now {}", level.value)),
            };
            return Ok((how, check));
        }
        Ok((how, value_check(value, self.current_value(e).ok().flatten().as_deref())))
    }

    /// Where the element is on screen now (read live), None when it is off screen or has no area. Use it right
    /// before acting on a point planned from an older snapshot: if it moved, the point is stale.
    pub fn live_rect(&self, e: &Element) -> Result<Option<foxy_core::Rect>> {
        let el = self.live(e)?;
        // SAFETY: reading current properties of a live element.
        unsafe {
            if el.CurrentIsOffscreen().is_ok_and(|o| o.as_bool()) {
                return Ok(None);
            }
            let r = crate::win::to_rect(&el.CurrentBoundingRectangle()?);
            Ok((!r.is_empty()).then_some(r))
        }
    }

    /// Scrolls the element into view through UI Automation (web pages, lists); false when it can't.
    pub fn scroll_into_view(&self, e: &Element) -> Result<bool> {
        let el = self.live(e)?;
        // SAFETY: plain COM calls on a live element; the pattern is only used when provided.
        unsafe {
            let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId) else { return Ok(false) };
            Ok(p.ScrollIntoView().is_ok())
        }
    }

    /// The point UI Automation says clicks the element (its visible, unobstructed part), if it knows one.
    pub fn clickable_point(&self, e: &Element) -> Result<Option<(i32, i32)>> {
        let el = self.live(e)?;
        let mut pt = POINT::default();
        // SAFETY: pt is a valid out pointer; a live element.
        let ok = unsafe { el.GetClickablePoint(&mut pt) }.is_ok_and(|b| b.as_bool());
        Ok(ok.then_some((pt.x, pt.y)))
    }

    /// Whether the element has the keyboard focus now (read live).
    pub fn has_focus(&self, e: &Element) -> Result<bool> {
        let el = self.live(e)?;
        // SAFETY: reading a current property of a live element.
        Ok(unsafe { el.CurrentHasKeyboardFocus() }.is_ok_and(|f| f.as_bool()))
    }

    /// The text a field holds now: its Value, else its text pattern (rich editors, contenteditable areas), at most
    /// 20 000 characters. None when it exposes neither.
    pub fn field_text(&self, e: &Element) -> Result<Option<String>> {
        if let Some(v) = self.current_value(e)? {
            return Ok(Some(v));
        }
        self.text(e, 20_000)
    }

    /// The current text of a field (Value pattern), read live; None when it has none.
    pub fn current_value(&self, e: &Element) -> Result<Option<String>> {
        let el = self.live(e)?;
        // SAFETY: plain COM calls on a live element; the pattern is only used when provided.
        unsafe {
            let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) else { return Ok(None) };
            Ok(Some(String::from_utf16_lossy(&p.CurrentValue()?)))
        }
    }
}

/// "on", "off" or "mixed" for a UIA toggle state.
fn toggle_word(state: i32) -> &'static str {
    if state == ToggleState_On.0 {
        "on"
    } else if state == ToggleState_Off.0 {
        "off"
    } else {
        "mixed"
    }
}

/// The selection of a focused text field as UTF-16 offsets into `value` (start, end), from its text pattern. None
/// when the field has no text pattern, no single selection, or its text differs from `value`.
fn selection_in(el: &IUIAutomationElement, value: &str) -> Option<(usize, usize)> {
    // SAFETY: plain COM calls on a live element and the ranges it returns.
    unsafe {
        let tp = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
        let doc = tp.DocumentRange().ok()?;
        if !same_text(&String::from_utf16_lossy(&doc.GetText(-1).ok()?), value) {
            return None;
        }
        let sel = tp.GetSelection().ok()?;
        if sel.Length().ok()? != 1 {
            return None;
        }
        let range = sel.GetElement(0).ok()?;
        let before = doc.Clone().ok()?;
        before.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start).ok()?;
        let start = before.GetText(-1).ok()?.len();
        let len = range.GetText(-1).ok()?.len();
        Some((start, start + len))
    }
}

/// Equal up to line endings ("\r\n", "\r" and "\n" are one line break).
fn same_text(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    norm(a) == norm(b)
}

/// `old` with `text` put over the UTF-16 range `caret` (start, end), or at the end without one.
pub(crate) fn splice(old: &str, caret: Option<(usize, usize)>, text: &str) -> String {
    let units: Vec<u16> = old.encode_utf16().collect();
    let (start, end) = caret.map_or((units.len(), units.len()), |(s, e)| (s.min(units.len()), e.clamp(s.min(units.len()), units.len())));
    let mut out = String::from_utf16_lossy(&units[..start]);
    out.push_str(text);
    out.push_str(&String::from_utf16_lossy(&units[end..]));
    out
}

/// Compares the field after setting it with what was wanted and what was there before.
pub(crate) fn judge(old: &str, wanted: &str, now: &str) -> Inserted {
    if same_text(now, wanted) {
        Inserted::Done
    } else if same_text(now, old) {
        Inserted::Unchanged
    } else {
        Inserted::Other(now.to_string())
    }
}

/// How many percent of a scrollable area one wheel notch (~100 px) moves, given the visible share of the content
/// (`view`, percent) and the visible height in pixels.
pub(crate) fn notch_percent(view: f64, height: i32) -> f64 {
    let view = view.clamp(0.1, 100.0);
    let height = height.max(100) as f64;
    let content = height * 100.0 / view;
    if content <= height + 1.0 { 0.0 } else { (100.0 * 100.0 / (content - height)).min(100.0) }
}

/// A number typed by a person or a model: "40", "40%", "2,5", "-3", or a time "1:30" / "1:02:03" in seconds.
pub fn parse_number(s: &str) -> Option<f64> {
    let t = s.trim().trim_end_matches('%').trim();
    if t.contains(':') {
        return t.split(':').try_fold(0.0, |acc, part| part.trim().parse::<u32>().ok().map(|n| acc * 60.0 + n as f64));
    }
    t.replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite())
}

/// A RuntimeId string ("42.1.7") as the VARIANT (array of i32) a UIA property condition needs.
fn runtime_id_variant(runtime_id: &str) -> Result<VARIANT> {
    let ints: Vec<i32> =
        runtime_id.split('.').map(str::parse).collect::<std::result::Result<_, _>>().context("bad runtime id")?;
    // SAFETY: the array is created with exactly `ints.len()` i32 slots, filled while locked, then handed to the
    // VARIANT, which owns it from then on (VariantClear frees it).
    unsafe {
        let psa = SafeArrayCreateVector(VT_I4, 0, ints.len() as u32);
        if psa.is_null() {
            bail!("out of memory");
        }
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        SafeArrayAccessData(psa, &mut data)?;
        std::ptr::copy_nonoverlapping(ints.as_ptr(), data as *mut i32, ints.len());
        SafeArrayUnaccessData(psa)?;
        let mut v = VARIANT::default();
        (*v.Anonymous.Anonymous).vt = VARENUM(VT_ARRAY.0 | VT_I4.0);
        (*v.Anonymous.Anonymous).Anonymous.parray = psa;
        Ok(v)
    }
}

fn build_request(automation: &IUIAutomation) -> windows::core::Result<IUIAutomationCacheRequest> {
    const PROPS: [UIA_PROPERTY_ID; 18] = [
        UIA_NamePropertyId,
        UIA_ControlTypePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_HasKeyboardFocusPropertyId,
        UIA_AutomationIdPropertyId,
        UIA_IsPasswordPropertyId,
        UIA_ValueValuePropertyId,
        UIA_RuntimeIdPropertyId,
        // States and levels, so the model sees "on", "expanded", "Volume 40%" without a screenshot.
        UIA_ToggleToggleStatePropertyId,
        UIA_ExpandCollapseExpandCollapseStatePropertyId,
        UIA_SelectionItemIsSelectedPropertyId,
        UIA_RangeValueValuePropertyId,
        UIA_RangeValueMinimumPropertyId,
        UIA_RangeValueMaximumPropertyId,
        // Web page structure: Chromium reports heading levels, Firefox only the ARIA role.
        UIA_HeadingLevelPropertyId,
        UIA_AriaRolePropertyId,
    ];
    // SAFETY: plain COM calls on live interfaces.
    unsafe {
        let request = automation.CreateCacheRequest()?;
        for p in PROPS {
            request.AddProperty(p)?;
        }
        // The whole control-view subtree comes back in one call, with its structure (cached children).
        request.SetTreeScope(TreeScope_Subtree)?;
        request.SetTreeFilter(&automation.ControlViewCondition()?)?;
        // Only cached data is needed, no live references: cheaper to marshal.
        request.SetAutomationElementMode(AutomationElementMode_None)?;
        Ok(request)
    }
}

/// Depth-first walk of the cached tree in reading order. Plumbing (scroll bars, title bars) is skipped with
/// everything inside it; a child that only repeats its parent's name is skipped, but not what is inside it.
fn walk(
    el: &IUIAutomationElement,
    parent: (&str, &str),
    in_page: bool,
    depth: usize,
    visited: &mut usize,
    out: &mut Vec<Candidate>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    // SAFETY: reading cached children of a cached element is an in-process call.
    let Ok(children) = (unsafe { el.GetCachedChildren() }) else { return };
    // SAFETY: as above.
    let len = unsafe { children.Length() }.unwrap_or(0);
    for i in 0..len {
        if *visited >= MAX_VISITED {
            return;
        }
        *visited += 1;
        // SAFETY: index is within Length().
        let Ok(child) = (unsafe { children.GetElement(i) }) else { continue };
        let mut c = read(&child);
        if c.kind == Some(Kind::Internal) {
            continue;
        }
        c.in_page = in_page;
        let (name, role) = (clean_name(&c.name), c.role);
        let child_in_page = in_page || role == "document";
        if !repeats_parent(&c, parent.0, parent.1) {
            out.push(c);
        }
        walk(&child, (&name, role), child_in_page, depth + 1, visited, out);
    }
}

/// Reads the cached properties of one element. Missing properties become defaults.
fn read(el: &IUIAutomationElement) -> Candidate {
    // SAFETY: all calls read the element's cache (in-process); results are owned values.
    unsafe {
        let ct = el.CachedControlType().map(|t| t.0).unwrap_or(0);
        let (role, kind) = role(ct);
        Candidate {
            role,
            kind: Some(kind),
            name: el.CachedName().map(|b| String::from_utf16_lossy(&b)).unwrap_or_default(),
            value: cached_string(el, UIA_ValueValuePropertyId),
            rect: el.CachedBoundingRectangle().map(|r| crate::win::to_rect(&r)).unwrap_or_default(),
            enabled: el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
            offscreen: el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false),
            focused: el.CachedHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false),
            password: el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false),
            automation_id: el.CachedAutomationId().map(|b| String::from_utf16_lossy(&b)).unwrap_or_default(),
            runtime_id: cached_runtime_id(el),
            checked: match cached(el, UIA_ToggleToggleStatePropertyId, variant_i32) {
                Some(0) => Some(false),
                Some(1) => Some(true),
                _ => None,
            },
            expanded: cached(el, UIA_ExpandCollapseExpandCollapseStatePropertyId, variant_i32)
                == Some(ExpandCollapseState_Expanded.0),
            selected: cached(el, UIA_SelectionItemIsSelectedPropertyId, variant_bool) == Some(true),
            level: match (
                cached(el, UIA_RangeValueValuePropertyId, variant_f64),
                cached(el, UIA_RangeValueMinimumPropertyId, variant_f64),
                cached(el, UIA_RangeValueMaximumPropertyId, variant_f64),
            ) {
                // Chromium reports 0..0 for things that merely could have a range; only real ranges count.
                (Some(value), Some(min), Some(max)) if max > min => Some(Level { value, min, max }),
                _ => None,
            },
            heading: cached(el, UIA_HeadingLevelPropertyId, variant_i32).is_some_and(|l| l > HEADING_LEVEL_NONE)
                || cached_string(el, UIA_AriaRolePropertyId) == "heading",
            in_page: false,
        }
    }
}

/// A cached property read with `get`; None when absent or of another type (UIA's "not supported" marker).
fn cached<T>(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID, get: fn(&VARIANT) -> Option<T>) -> Option<T> {
    // SAFETY: the VARIANT comes from UIA and is read by `get` according to its `vt`, then cleared.
    unsafe {
        let mut v = el.GetCachedPropertyValue(prop).ok()?;
        let out = get(&v);
        clear(&mut v);
        out
    }
}

fn variant_i32(v: &VARIANT) -> Option<i32> {
    // SAFETY: the union is read only as the member its `vt` names.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_I4).then(|| inner.Anonymous.lVal)
    }
}

fn variant_f64(v: &VARIANT) -> Option<f64> {
    // SAFETY: the union is read only as the member its `vt` names.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_R8).then(|| inner.Anonymous.dblVal).filter(|n| n.is_finite())
    }
}

fn variant_bool(v: &VARIANT) -> Option<bool> {
    // SAFETY: the union is read only as the member its `vt` names.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_BOOL).then(|| inner.Anonymous.boolVal.0 != 0)
    }
}

/// A cached BSTR property; empty when absent or not a string (e.g. UIA's "not supported" marker).
fn cached_string(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> String {
    // SAFETY: the VARIANT comes from UIA and is read according to its `vt`, then cleared.
    unsafe {
        let Ok(mut v) = el.GetCachedPropertyValue(prop) else { return String::new() };
        let inner = &v.Anonymous.Anonymous;
        let s = if inner.vt == VT_BSTR { String::from_utf16_lossy(&inner.Anonymous.bstrVal) } else { String::new() };
        clear(&mut v);
        s
    }
}

/// The cached RuntimeId (an int array) joined with '.'.
fn cached_runtime_id(el: &IUIAutomationElement) -> String {
    // SAFETY: the SAFEARRAY is accessed only when the VARIANT says it is a one-dimensional array of i32, and
    // the bounds come from the array itself; the data is unlocked and the VARIANT cleared afterwards.
    unsafe {
        let Ok(mut v) = el.GetCachedPropertyValue(UIA_RuntimeIdPropertyId) else { return String::new() };
        let inner = &v.Anonymous.Anonymous;
        let mut out = String::new();
        if inner.vt.0 == (VT_ARRAY.0 | VT_I4.0) && !inner.Anonymous.parray.is_null() {
            let psa = inner.Anonymous.parray;
            if let (Ok(lo), Ok(hi)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1)) {
                let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
                if hi >= lo && SafeArrayAccessData(psa, &mut data).is_ok() {
                    let ints = std::slice::from_raw_parts(data as *const i32, (hi - lo + 1) as usize);
                    out = ints.iter().map(i32::to_string).collect::<Vec<_>>().join(".");
                    let _ = SafeArrayUnaccessData(psa);
                }
            }
        }
        clear(&mut v);
        out
    }
}

fn clear(v: &mut VARIANT) {
    // SAFETY: v is a valid VARIANT owned by us; VariantClear frees what it holds.
    let _ = unsafe { VariantClear(v) };
}

/// Child windows of class `Chrome_RenderWidgetHostHWND` (Chromium/Electron web content).
fn chromium_widgets(top: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, lparam: LPARAM) -> BOOL {
        if class_name(h) == "Chrome_RenderWidgetHostHWND" {
            // SAFETY: lparam is the &mut Vec<HWND> passed below, alive for the whole enumeration.
            unsafe { (*(lparam.0 as *mut Vec<HWND>)).push(h) };
        }
        BOOL(1)
    }
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY: the callback only touches `found`, which outlives the call.
    unsafe {
        let _ = EnumChildWindows(Some(top), Some(collect), LPARAM(&mut found as *mut Vec<HWND> as isize));
    }
    found
}

fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: p is a valid out pointer.
    match unsafe { GetCursorPos(&mut p) } {
        Ok(()) => (p.x, p.y),
        Err(_) => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_come_in_many_spellings() {
        assert_eq!(parse_number("40"), Some(40.0));
        assert_eq!(parse_number(" 40 % "), Some(40.0));
        assert_eq!(parse_number("2,5"), Some(2.5));
        assert_eq!(parse_number("-3"), Some(-3.0));
        assert_eq!(parse_number("1:30"), Some(90.0));
        assert_eq!(parse_number("1:02:03"), Some(3723.0));
        assert_eq!(parse_number("loud"), None);
        assert_eq!(parse_number("NaN"), None);
        assert_eq!(parse_number("1:x"), None);
    }

    #[test]
    fn text_goes_in_at_the_caret_or_the_end() {
        assert_eq!(splice("hello", None, " world"), "hello world");
        assert_eq!(splice("hello", Some((0, 0)), ">"), ">hello");
        assert_eq!(splice("hello", Some((1, 4)), "ipp"), "hippo", "a selection is replaced");
        assert_eq!(splice("héllo🦊", Some((7, 7)), "!"), "héllo🦊!", "offsets are UTF-16 units");
        assert_eq!(splice("ab", Some((9, 12)), "c"), "abc", "out-of-range offsets clamp");
    }

    #[test]
    fn read_back_decides_the_outcome() {
        assert_eq!(judge("a", "ab", "ab"), Inserted::Done);
        assert_eq!(judge("a", "a\nb", "a\r\nb"), Inserted::Done, "line endings don't matter");
        assert_eq!(judge("a", "ab", "a"), Inserted::Unchanged);
        assert_eq!(judge("a", "ab", "AB"), Inserted::Other("AB".into()));
    }

    #[test]
    fn a_notch_scrolls_about_100_px() {
        // 1000 px visible of 4000 px content: 3000 px of travel, 100 px is 3.3%.
        assert!((notch_percent(25.0, 1000) - 3.333).abs() < 0.01);
        assert_eq!(notch_percent(100.0, 800), 0.0, "everything is visible");
    }

    #[test]
    fn runtime_ids_become_int_arrays() {
        let mut v = runtime_id_variant("42.-1.7").unwrap();
        // SAFETY: test reads back the VARIANT it just built.
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            assert_eq!(inner.vt.0, VT_ARRAY.0 | VT_I4.0);
            assert_eq!(SafeArrayGetUBound(inner.Anonymous.parray, 1).unwrap(), 2);
        }
        clear(&mut v);
        assert!(runtime_id_variant("4.x").is_err());
    }
}
