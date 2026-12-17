//! foxy-eyes: what Foxy sees.
//!
//! - [`Eyes::snapshot`] reads the target window through UI Automation in one cross-process call and turns it into
//!   a compact [`foxy_core::Scene`] with stable element ids.
//! - [`list_windows`] / [`target_window`] describe the top-level windows.
//! - [`screenshot_png`] captures pixels with the mouse cursor drawn in, so the model sees the mouse.
//! - [`ocr`] reads text from pixels with the built-in Windows.Media.Ocr engine.
//! - [`Eyes::set_value`], [`Eyes::focus`], [`Eyes::invoke`], [`Eyes::insert_text`], [`Eyes::scroll`] and
//!   [`Eyes::text`] act on or read one element of the latest snapshot through UI Automation patterns, without the
//!   mouse, the keyboard or the window in front (sliders, buttons, fields, hidden controls, page text).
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
pub use uia::{Eyes, Inserted, SnapshotOptions, parse_number};
pub use win::{WindowInfo, list_windows, local_time, target_window, virtual_screen};
