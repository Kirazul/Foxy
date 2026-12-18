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
//! - [`Eyes::perform`] and [`Eyes::set_value_checked`] do an accessibility action and read the result back
//!   ([`Check`]); [`Eyes::add_ocr`] merges text found only in pixels into a scene; [`screenshot_marked_png`] draws
//!   numbered boxes matching element ids on a screenshot (set-of-marks).
//!
//! All coordinates are physical pixels on the virtual desktop (the app is per-monitor DPI aware v2).

//! - [`framework`] tells what an app is built with (Win32, WPF, Electron, Qt, a game, a terminal, a remote
//!   desktop…) and how to see and drive it; [`Eyes::find_item`] reaches items of virtualized lists;
//!   [`terminal`] reads terminals' exact text; [`readiness`] says whether an app is ready for input; [`bus`] hears
//!   the moment an app changes (WinEvents and DXGI dirty rectangles) during a task.

mod act;
mod atlas;
pub mod bus;
mod capture;
mod com;
pub mod framework;
mod ground;
mod items;
mod marks;
mod ocr;
pub mod readiness;
mod roles;
mod select;
pub mod terminal;
mod uia;
mod win;

pub use act::{Action, Check, value_check};
pub use atlas::MenuCommand;
pub use framework::{AppTech, Tech};
pub use capture::{capture_pixels, pixels_changed, screenshot_png, set_capture_window, thumbnail};
pub use ground::OCR_ROLE;
pub use marks::screenshot_marked_png;
pub use ocr::{OcrLine, ocr};
pub use uia::{Eyes, Inserted, SnapshotOptions, parse_number};
pub use win::{WindowInfo, list_windows, local_time, process_path, target_window, virtual_screen};
