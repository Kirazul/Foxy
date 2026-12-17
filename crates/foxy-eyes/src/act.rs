//! The accessibility actions an element offers, and how an action's effect was checked.
//!
//! Verification follows the vocabulary of Orca's computer-use contract, so a client never mistakes "the call
//! returned" for "it worked": `verified` means the new state was read back; `unverified` says why it wasn't.

use std::fmt;

/// An action done through a UI Automation pattern, without the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Invoke,
    Toggle,
    Select,
    Expand,
    Collapse,
    ScrollIntoView,
    Focus,
    ContextMenu,
}

impl Action {
    pub const ALL: [Action; 8] = [
        Action::Invoke,
        Action::Toggle,
        Action::Select,
        Action::Expand,
        Action::Collapse,
        Action::ScrollIntoView,
        Action::Focus,
        Action::ContextMenu,
    ];

    /// The name clients use.
    pub fn name(self) -> &'static str {
        match self {
            Action::Invoke => "invoke",
            Action::Toggle => "toggle",
            Action::Select => "select",
            Action::Expand => "expand",
            Action::Collapse => "collapse",
            Action::ScrollIntoView => "scroll_into_view",
            Action::Focus => "focus",
            Action::ContextMenu => "context_menu",
        }
    }

    /// Parses a client's name for an action ("scroll-into-view", "Expand", "press" for invoke…).
    pub fn parse(name: &str) -> Option<Action> {
        let n = name.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        Some(match n.as_str() {
            "invoke" | "press" | "click" | "activate" | "default" => Action::Invoke,
            "toggle" | "check" | "uncheck" => Action::Toggle,
            "select" => Action::Select,
            "expand" | "open" => Action::Expand,
            "collapse" | "close" => Action::Collapse,
            "scroll_into_view" | "scroll_to" | "show" => Action::ScrollIntoView,
            "focus" => Action::Focus,
            "context_menu" | "menu" | "show_menu" | "right_click" => Action::ContextMenu,
            _ => return None,
        })
    }
}

/// How an action's effect was checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// The changed state or value was read back and matches (what was read).
    Verified(String),
    /// The call succeeded but nothing could be read back, or it doesn't match (why).
    Unverified(String),
}

impl Check {
    pub fn is_verified(&self) -> bool {
        matches!(self, Check::Verified(_))
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Check::Verified(what) => write!(f, "verified ({what})"),
            Check::Unverified(why) => write!(f, "unverified ({why})"),
        }
    }
}

/// Compares a field's text read back after setting it with what was asked. Fields may reformat what they get
/// (trailing spaces, thousands separators), so only whitespace-insensitive equality counts.
pub fn value_check(wanted: &str, read: Option<&str>) -> Check {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    match read {
        None => Check::Unverified("the value can't be read back".into()),
        Some(r) if squash(r) == squash(wanted) => Check::Verified("value read back".into()),
        Some(r) => Check::Unverified(format!("the field now holds \"{}\"", foxy_core::clip(r, 60))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_round_trip_and_accept_spellings() {
        for a in Action::ALL {
            assert_eq!(Action::parse(a.name()), Some(a));
        }
        assert_eq!(Action::parse("Scroll-Into-View"), Some(Action::ScrollIntoView));
        assert_eq!(Action::parse(" press "), Some(Action::Invoke));
        assert_eq!(Action::parse("right click"), Some(Action::ContextMenu));
        assert_eq!(Action::parse("dance"), None);
    }

    #[test]
    fn checks_read_like_orca() {
        assert_eq!(Check::Verified("now on".into()).to_string(), "verified (now on)");
        assert_eq!(value_check("hello  world", Some("hello world")), Check::Verified("value read back".into()));
        assert!(!value_check("42", Some("41")).is_verified());
        assert!(value_check("42", Some("41")).to_string().contains("\"41\""));
        assert!(!value_check("x", None).is_verified());
    }
}
