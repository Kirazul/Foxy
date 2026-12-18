//! Foxy's guard: decides in code how risky an action is, and notices when the user takes over.
//!
//! The model never decides risk. Every action is classified here from facts on screen (the target's role and
//! name, the window, the keys) before it runs.

mod risk;
mod takeover;

pub use risk::{
    AppAction, Verdict, classify_app_action, classify_click, classify_clipboard, classify_drag, classify_draw, classify_hover, classify_upload, classify_keys,
    classify_launch, classify_set_value, classify_type, classify_window,
};
pub use takeover::Takeover;

/// Full access mode (`FOXY_FULL_ACCESS=1`): actions that would need approval run without asking (they are still
/// logged). Hard blocks and user takeover stay on.
pub fn full_access() -> bool {
    std::env::var("FOXY_FULL_ACCESS").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}
