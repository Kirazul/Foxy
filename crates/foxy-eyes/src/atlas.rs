//! The menu atlas of an app: every command its menus list, with the shortcut and access key they show, read through
//! UI Automation without clicking. Closed menus are opened with the ExpandCollapse pattern and closed again, one at a
//! time, within a time budget. Controls outside menus that publish a shortcut (toolbar buttons) are read too.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationElementArray,
    IUIAutomationExpandCollapsePattern, TreeScope_Children, TreeScope_Descendants, UIA_AcceleratorKeyPropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
    UIA_MenuItemControlTypeId, UIA_ProcessIdPropertyId,
};
use windows::core::BSTR;

use crate::uia::Eyes;
use crate::win::hwnd;

/// Menus opened at most.
const MAX_MENUS: usize = 14;
/// Commands kept at most.
const MAX_COMMANDS: usize = 400;
/// How long a menu gets to appear after it is opened.
const MENU_APPEAR: Duration = Duration::from_millis(120);

/// One command of an app's menus or toolbars.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuCommand {
    /// "File > Save as", or a toolbar button's name.
    pub path: String,
    /// The shortcut the app shows ("Ctrl+S"), if any.
    pub accelerator: String,
    /// The menu's access key ("Alt+F", "F"), if any.
    pub access_key: String,
}

fn text(b: windows::core::Result<BSTR>) -> String {
    b.map(|s| String::from_utf16_lossy(&s)).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn elements(a: Option<IUIAutomationElementArray>) -> Vec<IUIAutomationElement> {
    let Some(a) = a else { return Vec::new() };
    // SAFETY: plain COM calls on a live array.
    let n = unsafe { a.Length() }.unwrap_or(0);
    (0..n).filter_map(|i| unsafe { a.GetElement(i) }.ok()).collect()
}

fn control_type(a: &IUIAutomation, id: i32) -> Option<IUIAutomationCondition> {
    // SAFETY: plain COM call with a valid VARIANT.
    unsafe { a.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id)) }.ok()
}

fn command(path: String, el: &IUIAutomationElement) -> MenuCommand {
    // SAFETY: plain property reads on a live element.
    unsafe { MenuCommand { path, accelerator: text(el.CurrentAcceleratorKey()), access_key: text(el.CurrentAccessKey()) } }
}

impl Eyes {
    /// The commands of `window`'s menus (opening each closed menu and closing it again) and its controls that
    /// show a shortcut, within `budget`.
    pub fn menu_atlas(&self, window: isize, budget: Duration) -> Result<Vec<MenuCommand>> {
        let start = Instant::now();
        let a = self.automation();
        let mut out: Vec<MenuCommand> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut push = |c: MenuCommand, out: &mut Vec<MenuCommand>| {
            if !c.path.trim().is_empty() && out.len() < MAX_COMMANDS && seen.insert(format!("{}|{}", c.path, c.accelerator)) {
                out.push(c);
            }
        };
        // SAFETY: plain COM calls on live interfaces; conditions and VARIANTs live through each call.
        unsafe {
            let root = a.ElementFromHandle(hwnd(window))?;
            let pid = root.CurrentProcessId().unwrap_or(0);
            // Controls that publish a shortcut (toolbars, ribbons).
            if let Ok(empty) = a.CreatePropertyCondition(UIA_AcceleratorKeyPropertyId, &VARIANT::from(BSTR::new()))
                && let Ok(has_key) = a.CreateNotCondition(&empty)
            {
                for el in elements(root.FindAll(TreeScope_Descendants, &has_key).ok()) {
                    let name = text(el.CurrentName());
                    push(command(name, &el), &mut out);
                }
            }
            let (Some(bar_c), Some(item_c), Some(menu_c)) =
                (control_type(a, UIA_MenuBarControlTypeId.0), control_type(a, UIA_MenuItemControlTypeId.0), control_type(a, UIA_MenuControlTypeId.0))
            else {
                return Ok(out);
            };
            let popup_c = a
                .CreatePropertyCondition(UIA_ProcessIdPropertyId, &VARIANT::from(pid))
                .and_then(|p| a.CreateAndCondition(&menu_c, &p))
                .ok();
            let desktop = a.GetRootElement().ok();
            let bars = elements(root.FindAll(TreeScope_Descendants, &bar_c).ok());
            let mut opened = 0;
            // The title bar's system menu (restore, move, close) is the same in every app: skipped.
            let bars: Vec<_> = bars.into_iter().filter(|b| text(b.CurrentAutomationId()) != "SystemMenuBar").collect();
            for bar in bars.iter().take(2) {
                for top in elements(bar.FindAll(TreeScope_Children, &item_c).ok()) {
                    let name = text(top.CurrentName());
                    if name.is_empty() {
                        continue;
                    }
                    push(command(name.clone(), &top), &mut out);
                    if opened >= MAX_MENUS || start.elapsed() >= budget {
                        continue;
                    }
                    let Ok(p) = top.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) else { continue };
                    if p.Expand().is_err() {
                        continue;
                    }
                    opened += 1;
                    std::thread::sleep(MENU_APPEAR);
                    // The open menu: a popup window of the app (classic menus), or inside the window (modern ones).
                    let mut menus = popup_c.as_ref().and_then(|c| desktop.as_ref().map(|d| elements(d.FindAll(TreeScope_Children, c).ok()))).unwrap_or_default();
                    menus.extend(elements(top.FindAll(TreeScope_Descendants, &menu_c).ok()));
                    menus.extend(elements(root.FindAll(TreeScope_Descendants, &menu_c).ok()));
                    for menu in menus {
                        for item in elements(menu.FindAll(TreeScope_Descendants, &item_c).ok()) {
                            let n = text(item.CurrentName());
                            if !n.is_empty() {
                                push(command(format!("{name} > {n}"), &item), &mut out);
                            }
                        }
                    }
                    let _ = p.Collapse();
                }
            }
        }
        Ok(out)
    }
}
