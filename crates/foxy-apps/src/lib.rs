//! Foxy's typed app APIs, tried before the GUI: Excel, Word, Outlook and PowerPoint through COM automation, and
//! Explorer-level file actions through the shell.
//!
//! One API call replaces many clicks and reads its own result back, so it is faster and exact where the GUI is
//! slow and fragile. Every function returns an [`Outcome`]: a short human-readable result and a verification
//! readback (the written range re-read, the file checked on disk…).
//!
//! Safety rules kept in code here:
//! - Office: only the user's running instance (or a new visible one) is used, and it is never closed. Files opened
//!   by Foxy have their macros disabled. Outlook can only write drafts: there is no send.
//! - Files: deletes go to the Recycle Bin only, never permanently; nothing existing is replaced without a
//!   [`Permit`] that the guard gave after asking the user.
//! - Risk is decided by foxy-guard from the [`Preflight`] facts; [`ToolSpec::risk`] is only a hint.

mod com;
pub mod excel;
pub mod files;
pub mod outlook;
pub mod powerpoint;
mod tools;
pub mod word;

pub use com::{App, Start, Value, installed};
pub use tools::{Permit, Preflight, ToolSpec, call, describe, describe_available, is_app_tool, preflight};

/// The result of one app action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// What was done (or read), for the model and the log.
    pub summary: String,
    /// How it was verified: what was read back afterwards.
    pub check: String,
}

impl Outcome {
    pub fn new(summary: String, check: String) -> Outcome {
        Outcome { summary, check }
    }

    /// The text given to the model: the result, then a `verification:` line like Foxy's other tools.
    pub fn to_text(&self) -> String {
        format!("{}\nverification: {}", self.summary, self.check)
    }
}
