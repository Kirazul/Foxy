//! UI Automation control types as short role names, and how each kind is treated by the filter.

/// How the filter treats a role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Something you act on (button, edit, list item…): always kept.
    Interactive,
    /// Text, images, containers: kept only when named.
    Other,
    /// Plumbing (scroll bars, thumbs, title bars, separators): dropped together with everything inside it.
    Internal,
}

/// Role name and kind for a UIA `ControlType` id (`UIA_*ControlTypeId`, 50000…50040).
pub(crate) fn role(control_type: i32) -> (&'static str, Kind) {
    use Kind::*;
    match control_type {
        50000 => ("button", Interactive),
        50001 => ("calendar", Interactive),
        50002 => ("checkbox", Interactive),
        50003 => ("combobox", Interactive),
        50004 => ("edit", Interactive),
        50005 => ("link", Interactive),
        50006 => ("image", Other),
        50007 => ("listitem", Interactive),
        50008 => ("list", Other),
        50009 => ("menu", Other),
        50010 => ("menubar", Other),
        50011 => ("menuitem", Interactive),
        50012 => ("progressbar", Other),
        50013 => ("radio", Interactive),
        50014 => ("scrollbar", Internal),
        50015 => ("slider", Interactive),
        50016 => ("spinner", Interactive),
        50017 => ("statusbar", Other),
        50018 => ("tab", Other),
        50019 => ("tabitem", Interactive),
        50020 => ("text", Other),
        50021 => ("toolbar", Other),
        50022 => ("tooltip", Other),
        50023 => ("tree", Other),
        50024 => ("treeitem", Interactive),
        50025 => ("custom", Other),
        50026 => ("group", Other),
        50027 => ("thumb", Internal),
        50028 => ("grid", Other),
        50029 => ("dataitem", Interactive),
        50030 => ("document", Other),
        50031 => ("splitbutton", Interactive),
        50032 => ("window", Other),
        50033 => ("pane", Other),
        50034 => ("header", Other),
        50035 => ("headeritem", Interactive),
        50036 => ("table", Other),
        50037 => ("titlebar", Internal),
        50038 => ("separator", Internal),
        50039 => ("semanticzoom", Other),
        50040 => ("appbar", Other),
        _ => ("custom", Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_control_types() {
        assert_eq!(role(50000), ("button", Kind::Interactive));
        assert_eq!(role(50004), ("edit", Kind::Interactive));
        assert_eq!(role(50005).0, "link");
        assert_eq!(role(50013).0, "radio");
        assert_eq!(role(50020), ("text", Kind::Other));
        assert_eq!(role(50033), ("pane", Kind::Other));
    }

    #[test]
    fn plumbing_is_internal() {
        for ct in [50014, 50027, 50037, 50038] {
            assert_eq!(role(ct).1, Kind::Internal, "control type {ct}");
        }
    }

    #[test]
    fn unknown_types_are_custom() {
        assert_eq!(role(12345), ("custom", Kind::Other));
    }

    #[test]
    fn every_known_type_has_a_lowercase_name() {
        for ct in 50000..=50040 {
            let (name, _) = role(ct);
            assert!(!name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()), "{ct} -> {name}");
        }
    }
}
