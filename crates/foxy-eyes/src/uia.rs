//! UI Automation snapshots of one window, read in a single cross-process call.

use std::collections::HashSet;

use anyhow::{Context, Result};
use foxy_core::{Element, Scene};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BSTR, VT_I4, VariantClear};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationElement, TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_HasKeyboardFocusPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_RuntimeIdPropertyId, UIA_ValueValuePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetCursorPos, IsHungAppWindow, IsWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETOBJECT,
};
use windows::core::{BOOL, Interface};

use crate::com::ensure_com;
use crate::roles::{Kind, role};
use crate::select::{Candidate, Ids, budget, keep, to_element};
use crate::win::{WindowInfo, class_name, hwnd, list_windows, target_window, virtual_screen, window_info};

/// UIA's root object id for `WM_GETOBJECT`; asking for it switches Chromium's accessibility tree on.
const UIA_ROOT_OBJECT_ID: isize = -25;
/// Other windows listed in a scene.
const MAX_OTHER_WINDOWS: usize = 14;
/// Guards against pathological trees.
const MAX_DEPTH: usize = 64;
const MAX_VISITED: usize = 20_000;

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
    nudged: HashSet<isize>,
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
        Ok(Eyes { automation, request, ids: Ids::default(), revision: 0, nudged: HashSet::new() })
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
        self.nudge_chromium(h);

        // SAFETY: the request was built by this automation object; the handle is a top-level window.
        let root = unsafe { self.automation.ElementFromHandleBuildCache(h, &self.request) }
            .with_context(|| format!("UI Automation could not read \"{}\" ({})", w.title, w.process))?;
        let mut cands = Vec::with_capacity(512);
        let mut visited = 0usize;
        walk(&root, 0, &mut visited, &mut cands);
        cands.retain(|c| keep(c, &w.rect));

        let (picked, omitted) = budget(&cands, opts.max_elements);
        self.ids.begin(w.hwnd);
        let elements: Vec<Element> = picked
            .iter()
            .map(|&i| {
                let id = self.ids.id(&cands[i]);
                to_element(&cands[i], id)
            })
            .collect();
        let live: Vec<u32> = elements.iter().map(|e| e.id).collect();
        self.ids.prune(&live);

        let mut scene = self.base_scene(w);
        scene.elements = elements;
        scene.omitted = omitted;
        Ok(scene)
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
            omitted: 0,
        }
    }

    /// Chromium and Electron build their accessibility tree only when asked: ask once per render widget.
    fn nudge_chromium(&mut self, top: HWND) {
        for child in chromium_widgets(top) {
            if self.nudged.insert(child.0 as isize) {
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
    }
}

fn build_request(automation: &IUIAutomation) -> windows::core::Result<IUIAutomationCacheRequest> {
    const PROPS: [UIA_PROPERTY_ID; 10] = [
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
/// everything inside it.
fn walk(el: &IUIAutomationElement, depth: usize, visited: &mut usize, out: &mut Vec<Candidate>) {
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
        let c = read(&child);
        if c.kind == Some(Kind::Internal) {
            continue;
        }
        out.push(c);
        walk(&child, depth + 1, visited, out);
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
        }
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
