//! Items of virtualized lists (WPF, WinUI, UWP, Explorer): only the visible rows exist in the UI Automation tree, so
//! an item out of view can't be seen or clicked. [`Eyes::find_item`] asks the list itself
//! (`ItemContainerPattern.FindItemByProperty`), realizes the item (`VirtualizedItemPattern.Realize`) and scrolls it
//! into view, so the next look lists it with an id.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use foxy_core::Element;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomationElement, IUIAutomationItemContainerPattern, IUIAutomationScrollItemPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationVirtualizedItemPattern, UIA_ItemContainerPatternId,
    UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId,
    UIA_VirtualizedItemPatternId,
};
use windows::core::BSTR;

use crate::uia::Eyes;

/// Items walked at most when the exact name isn't found.
const MAX_WALK: usize = 20_000;
/// Time for the walk.
const WALK_BUDGET: Duration = Duration::from_millis(2500);

/// How a wanted name matches an item's name: exact (ignoring case) wins over the same name without its extension
/// (Explorer hides known extensions: "notepad.exe" shows as "notepad"), that over a prefix, a prefix over containing.
pub(crate) fn match_rank(wanted: &str, name: &str) -> Option<u8> {
    let (w, n) = (wanted.trim().to_lowercase(), name.trim().to_lowercase());
    let stem = w.rsplit_once('.').map(|(s, ext)| (s, ext.len())).filter(|(s, len)| !s.is_empty() && (1..=5).contains(len)).map(|(s, _)| s);
    if w.is_empty() || n.is_empty() {
        None
    } else if w == n {
        Some(0)
    } else if stem == Some(n.as_str()) {
        Some(1)
    } else if n.starts_with(&w) {
        Some(2)
    } else if n.contains(&w) {
        Some(3)
    } else {
        None
    }
}

impl Eyes {
    /// Finds the item named `name` in the virtualized list `list` (or the list around element `list`), even when
    /// it is out of view, realizes it and scrolls it into view; selects it too when `select`. Returns what was done.
    pub fn find_item(&self, list: &Element, name: &str, select: bool) -> Result<String> {
        let start = self.live(list)?;
        // SAFETY: plain COM calls on live interfaces; VARIANTs are owned and dropped.
        unsafe {
            let walker = self.automation().ControlViewWalker()?;
            let mut cur = start;
            let mut container: Option<(IUIAutomationElement, IUIAutomationItemContainerPattern)> = None;
            for _ in 0..12 {
                if let Ok(p) = cur.GetCurrentPatternAs::<IUIAutomationItemContainerPattern>(UIA_ItemContainerPatternId) {
                    container = Some((cur.clone(), p));
                    break;
                }
                match walker.GetParentElement(&cur) {
                    Ok(parent) => cur = parent,
                    Err(_) => break,
                }
            }
            let Some((host, items)) = container else {
                bail!("#{} is not a list that can search its items (no ItemContainer pattern); scroll it instead", list.id)
            };
            let host_name = String::from_utf16_lossy(&host.CurrentName().unwrap_or_default());
            // Exact name first: the list searches itself, in its own process, in one call.
            let exact = VARIANT::from(BSTR::from(name));
            let mut found = items.FindItemByProperty(None, UIA_NamePropertyId, &exact).ok();
            // The name without its extension, as Explorer shows files when extensions are hidden.
            if found.is_none()
                && let Some((stem, _)) = name.trim().rsplit_once('.').filter(|(s, e)| !s.is_empty() && (1..=5).contains(&e.len()))
            {
                found = items.FindItemByProperty(None, UIA_NamePropertyId, &VARIANT::from(BSTR::from(stem))).ok();
            }
            let mut walked = 0usize;
            if found.is_none() {
                // Else walk every item (property 0 = any), keeping the best partial match.
                let t = Instant::now();
                let mut best: Option<(u8, IUIAutomationElement)> = None;
                let mut prev: Option<IUIAutomationElement> = None;
                while walked < MAX_WALK && t.elapsed() < WALK_BUDGET {
                    let Ok(next) = items.FindItemByProperty(prev.as_ref(), UIA_PROPERTY_ID(0), &VARIANT::default()) else { break };
                    walked += 1;
                    let n = String::from_utf16_lossy(&next.CurrentName().unwrap_or_default());
                    if let Some(rank) = match_rank(name, &n)
                        && best.as_ref().is_none_or(|b| rank < b.0)
                    {
                        let done = rank == 0;
                        best = Some((rank, next.clone()));
                        if done {
                            break;
                        }
                    }
                    prev = Some(next);
                }
                found = best.map(|b| b.1);
            }
            let item = found.ok_or_else(|| anyhow!("no item named \"{name}\" in \"{host_name}\" ({walked} items looked at)"))?;
            let mut how = Vec::new();
            if let Ok(v) = item.GetCurrentPatternAs::<IUIAutomationVirtualizedItemPattern>(UIA_VirtualizedItemPatternId)
                && v.Realize().is_ok()
            {
                how.push("realized");
            }
            if let Ok(s) = item.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                && s.ScrollIntoView().is_ok()
            {
                how.push("scrolled into view");
            }
            if select
                && let Ok(s) = item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                && s.Select().is_ok()
            {
                how.push(if s.CurrentIsSelected().is_ok_and(|b| b.as_bool()) { "selected (verified)" } else { "selected" });
            }
            let item_name = String::from_utf16_lossy(&item.CurrentName().unwrap_or_default());
            let how = if how.is_empty() { "found (it was already in view)".to_string() } else { how.join(", ") };
            Ok(format!("\"{item_name}\" in \"{host_name}\": {how}; the new screen lists it with an id"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::match_rank;

    #[test]
    fn exact_beats_prefix_beats_contains() {
        assert_eq!(match_rank("notepad.exe", "Notepad.exe"), Some(0));
        assert_eq!(match_rank("notepad.exe", "notepad"), Some(1), "extensions hidden");
        assert_eq!(match_rank("note", "notepad.exe"), Some(2));
        assert_eq!(match_rank("pad", "notepad.exe"), Some(3));
        assert_eq!(match_rank("v1.2", "v1"), Some(1));
        assert_eq!(match_rank("calc", "notepad.exe"), None);
        assert_eq!(match_rank("", "x"), None);
    }
}
