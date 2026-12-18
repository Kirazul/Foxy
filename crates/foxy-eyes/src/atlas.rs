//! The menu atlas of an app: every command its menus list, with the shortcut and access key they show, read through
//! UI Automation without clicking. Closed menus are opened with the ExpandCollapse pattern and closed again, one at a
//! time, within a time budget. Controls outside menus that publish a shortcut (toolbar buttons) are read too.
//!
//! A classic Win32 menu bar is read directly from the window's menu handle instead: nothing opens on screen, and it
//! works while the window is behind others (UI Automation can only open the menus of the window in front).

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

/// A classic menu's text: "&Open\tCtrl+O" -> ("Open", "Ctrl+O", "o").
fn split_menu_text(raw: &str) -> (String, String, String) {
    let (label, keys) = raw.split_once('\t').unwrap_or((raw, ""));
    let mut name = String::new();
    let mut access = String::new();
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            match chars.next() {
                Some('&') => name.push('&'),
                Some(k) => {
                    if access.is_empty() {
                        access = k.to_lowercase().to_string();
                    }
                    name.push(k);
                }
                None => {}
            }
        } else {
            name.push(c);
        }
    }
    (name.trim().to_string(), keys.trim().to_string(), access)
}

/// The commands of a classic Win32 menu bar, read from its handle (submenus that are only filled when they open
/// come back empty).
fn win32_menu(window: isize) -> Vec<MenuCommand> {
    use windows::Win32::UI::WindowsAndMessaging::{GetMenu, GetMenuItemCount, GetMenuItemInfoW, HMENU, MENUITEMINFOW, MFT_SEPARATOR, MIIM_FTYPE, MIIM_STRING, MIIM_SUBMENU};
    fn walk(menu: HMENU, path: &str, depth: usize, out: &mut Vec<MenuCommand>) {
        // SAFETY: the menu handle comes from GetMenu/GetMenuItemInfo; the buffer outlives each call.
        let n = unsafe { GetMenuItemCount(Some(menu)) };
        for i in 0..n.max(0) as u32 {
            if out.len() >= MAX_COMMANDS {
                return;
            }
            let mut buf = [0u16; 256];
            let mut info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING | MIIM_SUBMENU | MIIM_FTYPE,
                dwTypeData: windows::core::PWSTR(buf.as_mut_ptr()),
                cch: buf.len() as u32 - 1,
                ..Default::default()
            };
            // SAFETY: as above.
            if unsafe { GetMenuItemInfoW(menu, i, true, &mut info) }.is_err() || (info.fType.0 & MFT_SEPARATOR.0) != 0 {
                continue;
            }
            let raw = String::from_utf16_lossy(&buf[..(info.cch as usize).min(buf.len())]);
            let (name, keys, access) = split_menu_text(&raw);
            if name.is_empty() {
                continue;
            }
            let here = if path.is_empty() { name } else { format!("{path} > {name}") };
            if !info.hSubMenu.is_invalid() && depth < 4 {
                walk(info.hSubMenu, &here, depth + 1, out);
            } else if !path.is_empty() {
                out.push(MenuCommand { path: here, accelerator: keys, access_key: access });
            }
        }
    }
    // SAFETY: GetMenu only reads the window's menu handle.
    let menu = unsafe { GetMenu(hwnd(window)) };
    let mut out = Vec::new();
    if !menu.is_invalid() {
        walk(menu, "", 0, &mut out);
    }
    out
}

/// The other visible top-level windows of `window`'s process.
fn sibling_windows(window: isize) -> Vec<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
    struct Find {
        pid: u32,
        skip: isize,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> windows::core::BOOL {
        // SAFETY: l is the &mut Find passed below, alive for the whole EnumWindows call.
        let f = unsafe { &mut *(l.0 as *mut Find) };
        let mut pid = 0;
        // SAFETY: reads window properties.
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == f.pid && h.0 as isize != f.skip && IsWindowVisible(h).as_bool() {
                f.found.push(h.0 as isize);
            }
        }
        true.into()
    }
    let mut pid = 0;
    // SAFETY: reads the window's process id.
    unsafe { GetWindowThreadProcessId(hwnd(window), Some(&mut pid)) };
    let mut f = Find { pid, skip: window, found: Vec::new() };
    if pid != 0 {
        // SAFETY: the callback only uses `f`, which outlives the call.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize)) };
    }
    f.found
}

impl Eyes {
    /// The commands of `window`'s menus (opening each closed menu and closing it again) and its controls that
    /// show a shortcut, within `budget`.
    pub fn menu_atlas(&self, window: isize, budget: Duration) -> Result<Vec<MenuCommand>> {
        let start = Instant::now();
        let mut classic = win32_menu(window);
        if classic.is_empty() {
            // A dialog in front (a start-up notice): the app's main window is another window of the same process.
            classic = sibling_windows(window).into_iter().map(win32_menu).find(|m| !m.is_empty()).unwrap_or_default();
        }
        if !classic.is_empty() {
            return Ok(classic);
        }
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

#[cfg(test)]
mod tests {
    #[test]
    fn classic_menu_text_splits_into_name_shortcut_and_access_key() {
        assert_eq!(super::split_menu_text("&Open archive\tCtrl+O"), ("Open archive".into(), "Ctrl+O".into(), "o".into()));
        assert_eq!(super::split_menu_text("Save && exit"), ("Save & exit".into(), "".into(), "".into()));
    }
}
