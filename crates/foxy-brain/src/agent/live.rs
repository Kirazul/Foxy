//! The live knowledge that needs Foxy's eyes: the menu atlas of the app in front (read once per app version, then
//! cached), for the `knowledge` tool and as a note when a known-atlas app comes in front.

use std::collections::BTreeSet;
use std::time::Duration;

use foxy_core::clip;
use serde_json::{Value, json};

use super::Run;
use crate::knowledge::{self, live};

/// Time budget for reading an app's menus the first time.
const ATLAS_BUDGET: Duration = Duration::from_millis(1500);
/// Commands with a shortcut shown in the note.
const NOTE_COMMANDS: usize = 15;

impl Run<'_> {
    /// The app in front, when Foxy has no built-in tips for it (an app it doesn't know) and it is not a browser,
    /// Explorer or Foxy: (name, exe path).
    fn unknown_app(&self) -> Option<(String, String)> {
        let s = &self.scene;
        let app = crate::learn::app_stem(&s.process);
        if app.is_empty() || app == "foxy" || knowledge::lookup(&s.process, &s.window_class, &s.window_title).is_some() {
            return None;
        }
        let exe = foxy_eyes::process_path(self.eyes.window());
        (!exe.is_empty()).then_some((app, exe))
    }

    /// The menu atlas of the app in front: cached for this version, else read now when `read` (once).
    pub(super) fn app_atlas(&mut self, read: bool) -> Option<(String, Vec<live::AtlasCommand>)> {
        let (app, exe) = self.unknown_app()?;
        let version = live::app_version(&exe);
        if let Some(found) = live::atlas(&app, &version) {
            return Some((app, found));
        }
        if !read {
            return None;
        }
        let t = std::time::Instant::now();
        let commands = self.eyes.menu_atlas(self.eyes.window(), ATLAS_BUDGET).ok()?;
        let commands = live::save_atlas(
            &app,
            &version,
            commands
                .into_iter()
                .map(|c| live::AtlasCommand { keys: if c.accelerator.is_empty() { String::new() } else { c.accelerator }, path: c.path })
                .collect(),
        );
        self.host.debug(&format!("menu atlas of {app}: {} commands in {} ms", commands.len(), t.elapsed().as_millis()));
        Some((app, commands))
    }

    /// The `knowledge` tool, with the menus of the app in front.
    pub(super) fn knowledge_tool(&mut self, a: &Value) -> String {
        let atlas = self.app_atlas(true);
        let process = self.scene.process.clone();
        knowledge::tool(a, &process, atlas.as_ref().map(|(app, c)| (app.as_str(), c.as_slice())))
    }

    /// A short note of an unknown app's commands and shortcuts when it first comes in front and its atlas is
    /// already known (no reading here).
    pub(super) fn atlas_note(&mut self, sent: &mut BTreeSet<String>) -> Option<Value> {
        let (app, commands) = self.app_atlas(false)?;
        if !sent.insert(app.clone()) {
            return None;
        }
        let shown: Vec<String> =
            commands.iter().filter(|c| !c.keys.is_empty()).take(NOTE_COMMANDS).map(|c| format!("{} ({})", clip(&c.path, 50), c.keys)).collect();
        (!shown.is_empty()).then(|| {
            json!({ "role": "user", "content": format!("Menus of {app} (read from the app; knowledge finds more): {}", shown.join("; ")) })
        })
    }
}
