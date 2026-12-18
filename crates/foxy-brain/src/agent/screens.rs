//! The screens the model is sent, kept cheap.
//!
//! The conversation is append-only (provider caches then reuse the whole history at a tenth of the price, and
//! Claude's thinking stays bound to it), so a screen once sent stays. To keep that cheap, a screen of the same
//! window comes as the changes against the previous one: new elements, changed elements (their new line) and the
//! ids that are gone. Element ids are stable while an element exists, so the latest full table plus the changes
//! after it is exactly the current screen. A full table is sent again for a new window, when the changes would be
//! about as long as the table, after [`MAX_DIFFS`] changes in a row, and after the history was shortened.

use foxy_core::{Scene, clip};
use serde_json::{Value, json};

/// Changes sent in a row before a full table again (the model then never has to add up a long chain).
const MAX_DIFFS: usize = 6;
/// Changes longer than this share of the full table are sent as the full table.
const DIFF_SHARE: usize = 50;
/// The history past which old screens, screenshots and long results are shortened (characters of the messages
/// after the system prompt). Shortening edits the history once (the cache is written again from there), so it
/// only pays for long tasks.
pub(super) const HISTORY_BUDGET: usize = 90_000;

/// What the model has been shown of the screen so far.
#[derive(Default)]
pub(super) struct Screens {
    /// The screen as the model knows it now (the last full table with the changes after it applied).
    seen: Option<Scene>,
    /// Changes sent since the last full table.
    diffs: usize,
}

impl Screens {
    /// The screen as a user message: the full table, or only what changed since the screen the model last saw.
    /// Screen text is tagged as untrusted data; `note` (Foxy's own remark about the last step) stays outside.
    pub(super) fn message(&mut self, scene: &Scene, note: Option<&str>) -> Value {
        let full = || format!("Screen now:\n<untrusted-screen-content>\n{}\n</untrusted-screen-content>", scene.to_text());
        let mut content = match self.seen.as_ref().and_then(|seen| changes(seen, scene)) {
            Some(Changes::None) if self.diffs < MAX_DIFFS => {
                self.diffs += 1;
                "Screen now: unchanged since the last screen.".to_string()
            }
            Some(Changes::Lines(lines)) if self.diffs < MAX_DIFFS => {
                let table = full();
                if lines.len() * 100 <= table.len() * DIFF_SHARE {
                    self.diffs += 1;
                    format!(
                        "Screen now: same window, only the changes since the last screen (+ new, ~ changed, - gone; \
                         everything else is as before):\n<untrusted-screen-content>\n{lines}\n</untrusted-screen-content>"
                    )
                } else {
                    self.diffs = 0;
                    table
                }
            }
            _ => {
                self.diffs = 0;
                full()
            }
        };
        self.seen = Some(scene.clone());
        if let Some(note) = note {
            content.push('\n');
            content.push_str(note);
        }
        json!({ "role": "user", "content": content })
    }

    /// The history lost its older screens: the next screen is a full table.
    pub(super) fn forget(&mut self) {
        self.seen = None;
        self.diffs = 0;
    }
}

enum Changes {
    None,
    Lines(String),
}

/// What changed from `before` to `now`, as table lines; None when it is another window (or the window moved, so
/// every point changed): then only a full table makes sense.
fn changes(before: &Scene, now: &Scene) -> Option<Changes> {
    if before.process != now.process || before.window_class != now.window_class || before.window_rect != now.window_rect {
        return None;
    }
    let (page_before, page_now) = (before.page_origin(), now.page_origin());
    let mut out: Vec<String> = Vec::new();
    if before.window_title != now.window_title {
        out.push(now.window_line());
    }
    let old: std::collections::HashMap<u32, String> =
        before.elements.iter().map(|e| (e.id, before.element_line(e, page_before))).collect();
    let mut kept = std::collections::HashSet::new();
    for e in &now.elements {
        let line = now.element_line(e, page_now);
        match old.get(&e.id) {
            Some(was) if *was == line => {}
            Some(_) => out.push(format!("~ {line}")),
            None => out.push(format!("+ {line}")),
        }
        kept.insert(e.id);
    }
    for e in before.elements.iter().filter(|e| !kept.contains(&e.id)) {
        let what = if e.name.is_empty() { e.role.clone() } else { format!("{} \"{}\"", e.role, clip(&e.name, 30)) };
        out.push(format!("- #{} {what}", e.id));
    }
    let footer = now.footer();
    if footer != before.footer() {
        out.push(if footer.trim().is_empty() { "(nothing scrolled away, no other windows)".into() } else { footer.trim_end().to_string() });
    }
    Some(if out.is_empty() { Changes::None } else { Changes::Lines(out.join("\n")) })
}

/// Characters of the conversation after the system prompt (images count by their encoded size / 40, about what
/// they cost next to text).
pub(super) fn history_chars(messages: &[Value]) -> usize {
    messages
        .iter()
        .skip(1)
        .map(|m| match &m["content"] {
            Value::String(s) => s.len(),
            Value::Array(parts) => parts
                .iter()
                .map(|p| p["text"].as_str().map_or(0, str::len) + p["image_url"]["url"].as_str().map_or(0, |u| u.len() / 40))
                .sum(),
            _ => 0,
        } + m["tool_calls"].as_array().map_or(0, |c| c.iter().map(|c| c.to_string().len()).sum()))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxy_core::{Element, Rect};

    fn el(id: u32, role: &str, name: &str, x: i32) -> Element {
        Element { id, role: role.into(), name: name.into(), rect: Rect::new(x, 10, 20, 20), enabled: true, ..Default::default() }
    }

    fn scene(elements: Vec<Element>) -> Scene {
        Scene {
            window_title: "Calculator".into(),
            process: "calc.exe".into(),
            window_class: "C".into(),
            window_rect: Rect::new(0, 0, 800, 600),
            elements,
            ..Default::default()
        }
    }

    fn text(m: &Value) -> String {
        m["content"].as_str().unwrap().to_string()
    }

    fn many() -> Vec<Element> {
        (1..=30).map(|i| el(i, "button", &format!("Key {i}"), i as i32 * 25)).collect()
    }

    #[test]
    fn the_first_screen_is_the_full_table() {
        let mut s = Screens::default();
        let m = text(&s.message(&scene(many()), None));
        assert!(m.starts_with("Screen now:\n<untrusted-screen-content>") && m.contains("#30 button \"Key 30\""));
    }

    #[test]
    fn a_change_in_the_same_window_sends_only_the_changes() {
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        let mut now = many();
        now[6].name = "Display 144".into(); // ~ #7
        now.remove(2); // - #3
        now.push(el(48, "text", "12 × 12 =", 900)); // + #48
        let m = text(&s.message(&scene(now), Some("Note: x")));
        assert!(m.contains("only the changes"), "{m}");
        assert!(m.contains("~ #7 button \"Display 144\""), "{m}");
        assert!(m.contains("+ #48 text \"12 × 12 =\""), "{m}");
        assert!(m.contains("- #3 button \"Key 3\""), "{m}");
        assert!(!m.contains("Key 20"), "unchanged elements are not repeated: {m}");
        assert!(m.ends_with("</untrusted-screen-content>\nNote: x"), "the note stays outside the tags: {m}");
    }

    #[test]
    fn an_unchanged_screen_is_one_line() {
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        assert_eq!(text(&s.message(&scene(many()), None)), "Screen now: unchanged since the last screen.");
    }

    #[test]
    fn a_title_change_is_sent_with_the_changes() {
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        let mut now = scene(many());
        now.window_title = "Calculator - Scientific".into();
        let m = text(&s.message(&now, None));
        assert!(m.contains("only the changes") && m.contains("foreground window: \"Calculator - Scientific\""), "{m}");
    }

    #[test]
    fn another_window_or_a_big_change_gets_the_full_table() {
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        let mut other = scene(many());
        other.process = "notepad.exe".into();
        assert!(!text(&s.message(&other, None)).contains("only the changes"), "a new window");
        let moved: Vec<Element> = many().into_iter().map(|mut e| {
            e.rect.y += 40;
            e
        }).collect();
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        assert!(!text(&s.message(&scene(moved), None)).contains("only the changes"), "everything changed");
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        let mut moved_window = scene(many());
        moved_window.window_rect.x += 5;
        assert!(!text(&s.message(&moved_window, None)).contains("only the changes"), "the window moved");
    }

    #[test]
    fn a_full_table_comes_back_after_a_few_changes_and_after_forgetting() {
        let mut s = Screens::default();
        s.message(&scene(many()), None);
        for i in 0..MAX_DIFFS {
            let mut now = many();
            now[0].name = format!("v{i}");
            assert!(text(&s.message(&scene(now), None)).contains("only the changes"));
        }
        let mut now = many();
        now[0].name = "again".into();
        assert!(!text(&s.message(&scene(now.clone()), None)).contains("only the changes"), "too many changes in a row");
        s.forget();
        assert!(!text(&s.message(&scene(now), None)).contains("unchanged"), "after forgetting, the full table");
    }

    #[test]
    fn history_size_counts_text_calls_and_images() {
        let msgs = vec![
            json!({ "role": "system", "content": "x".repeat(1000) }),
            json!({ "role": "user", "content": "abcd" }),
            json!({ "role": "user", "content": [{ "type": "text", "text": "ab" }, { "type": "image_url", "image_url": { "url": "u".repeat(400) } }] }),
        ];
        assert_eq!(history_chars(&msgs), 4 + 2 + 10, "the system prompt is not history");
    }
}
