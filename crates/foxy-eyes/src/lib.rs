//! foxy-eyes: what Foxy sees.
//!
//! - [`Eyes::snapshot`] reads the target window through UI Automation in one cross-process call and turns it into
//!   a compact [`foxy_core::Scene`] with stable element ids.
//! - [`list_windows`] / [`target_window`] describe the top-level windows.
//! - [`screenshot_png`] captures pixels with the mouse cursor drawn in, so the model sees the mouse.
//! - [`ocr`] reads text from pixels with the built-in Windows.Media.Ocr engine.
//!
//! All coordinates are physical pixels on the virtual desktop (the app is per-monitor DPI aware v2).

mod capture;
mod com;
mod ocr;
mod roles;
mod select;
mod uia;
mod win;

pub use capture::screenshot_png;
pub use ocr::{OcrLine, ocr};
pub use uia::{Eyes, SnapshotOptions};
pub use win::{WindowInfo, list_windows, target_window, virtual_screen};
