//! The tools the model can call, as JSON schemas (Chat Completions format).

use serde_json::{Value, json};

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": { "type": "object", "properties": properties, "required": required },
        }
    })
}

pub fn schema() -> Value {
    let mut tools = pc_schema();
    if let Some(list) = tools.as_array_mut() {
        // Typed app APIs (Office, files): only for the apps installed on this PC.
        list.extend(foxy_apps::describe_available().into_iter().map(|t| t.schema));
        // Reaching items of virtualized lists comes with awareness (off with FOXY_AWARE=0, to compare).
        if !crate::environment::enabled() {
            list.retain(|t| t["function"]["name"] != "find_item");
        }
        // Foxy's knowledge (built-in, the PC itself, the user's guides, the web) unless turned off.
        if crate::knowledge::enabled() {
            list.push(crate::knowledge::tool_schema());
            list.push(crate::knowledge::settings_schema());
        }
        list.push(tool(
            "run_workflow",
            "Replay a workflow that worked before (id shown with the plan), checking the screen after each step; it \
            hands back where the screen differs or text must be typed.",
            json!({
                "id": { "type": "string" },
                "value": { "type": "string", "description": "the value for {1}, e.g. the app or word of this request" }
            }),
            &["id"],
        ));
    }
    tools
}

/// The screen, mouse and keyboard tools. Descriptions stay short: how to work is in the system prompt.
fn pc_schema() -> Value {
    let coords = json!({ "type": "string", "enum": ["screen", "image", "grid"] });
    let point = json!({ "type": "array", "items": { "type": "number" } });
    let button = json!({ "type": "string", "enum": ["left", "right", "middle"] });
    json!([
        tool("click", "Click an element by id (preferred), or at x,y (screen), image_x,image_y (pixels of the latest \
            screenshot) or gx,gy (0-1000 grid over the window: canvases, games, boards).", json!({
            "id": { "type": "integer" },
            "x": { "type": "integer" }, "y": { "type": "integer" },
            "image_x": { "type": "integer" }, "image_y": { "type": "integer" },
            "gx": { "type": "number" }, "gy": { "type": "number" },
            "button": button,
            "count": { "type": "integer", "description": "2 double-click, 3 triple-click" },
            "hold_ms": { "type": "integer", "description": "long press" },
            "modifiers": { "type": "string", "description": "keys held during the click, e.g. \"ctrl+shift\"" }
        }), &[]),
        tool("type_text", "Type text into a field (id) or the focused one; read back when possible, never typed twice.", json!({
            "text": { "type": "string" },
            "id": { "type": "integer" },
            "submit": { "type": "boolean", "description": "press Enter after the text" },
            "paste": { "type": "boolean", "description": "through the clipboard: for text over ~200 characters" },
            "method": { "type": "string", "enum": ["auto", "keys", "scancodes"], "description": "keys: real key presses (autocomplete); scancodes: games, raw keyboard apps" }
        }), &["text"]),
        tool("press_keys", "Press keys or shortcuts (\"enter\", \"ctrl+s\", \"ctrl+l\"), space-separated for a sequence. \
            hold_ms holds one key or combo (games). For Shift or Ctrl during a click or drag use their modifiers.", json!({
            "keys": { "type": "string" },
            "hold_ms": { "type": "integer" }
        }), &["keys"]),
        tool("scroll", "Scroll over an element (default: the window centre) or at a point. amount: wheel notches, + down \
            (or right with horizontal), - up.", json!({
            "id": { "type": "integer" },
            "amount": { "type": "integer" },
            "at": point,
            "coords": coords,
            "horizontal": { "type": "boolean" }
        }), &["amount"]),
        tool("drag", "One smooth real drag with the button held: sliders, files onto folders or windows, selections, \
            window edges, game pieces, map panning. from/to: element id or [x, y] in coords; path adds points between.", json!({
            "from": { "description": "element id or [x, y]" },
            "to": { "description": "element id or [x, y]" },
            "path": { "type": "array", "items": point },
            "coords": coords,
            "button": button,
            "modifiers": { "type": "string", "description": "e.g. \"ctrl\" to copy" },
            "speed": { "type": "string", "enum": ["fast", "normal", "slow"], "description": "fast: game pieces, sliders; slow: between apps" },
            "hold_ms": { "type": "integer", "description": "hold still after pressing (long-press drags)" }
        }), &["from", "to"]),
        tool("draw", "Paint a picture in a canvas app (Paint, a web canvas) in ONE call: give scene, and Foxy lays it \
            out from his library of ~500 flat illustrations and paints it in full colour with exact colours, outlines \
            and fills, then checks the canvas and fixes it. Scene lines (; or newline): \"sky day|sunset|dawn|night|cloudy|storm|space\", \
            \"ground grass|garden|field|road|beach|sea|lake|snow|sand|city|dirt|floor|none\", then things by name in \
            any language (\"house\", \"2 trees\", \"car red\", \"chat\", \"Katze\"), optional \"at X Y\" (bottom-centre, % of \
            the canvas) and \"size S\" (% of the height), \"flip\"; styles \"vivid\", \"pastel\", \"shiny\"; own shapes \
            \"circle x y r #hex\", \"rect x y w h #hex\". To change the last painting start with \"edit\" and give only \
            the changes: \"edit; vivid; tree; remove cat; sky sunset\". svg: an own short SVG to paint instead (or with \
            the scene). find: look names up in the library (\"find\": \"giraffe, castle\" or \"all\") without drawing. \
            commands: Foxy Ink line strokes in a 1000x1000 space (\"pen pencil #hex 3\", \"line x1 y1 x2 y2\", \
            \"circle cx cy r\", \"rect x y w h\", SVG path data, \"fill x y\") for line art only. mode image pastes svg \
            as a picture; mode overlay shows strokes on Foxy's overlay only.", json!({
            "scene": { "type": "string" },
            "svg": { "type": "string" },
            "find": { "type": "string" },
            "commands": { "type": "string" },
            "mode": { "type": "string", "enum": ["paint", "strokes", "image", "overlay"] },
            "canvas": { "description": "element id or [x, y, w, h]" },
            "coords": { "type": "string", "enum": ["screen", "image", "grid"] },
            "speed": { "type": "string", "enum": ["fast", "normal", "slow"] }
        }), &[]),
        tool("guide", "Show the user where something is, without clicking: marks on Foxy's overlay, one per line: \
            \"point #id \\\"label\\\"\" or \"point x y \\\"label\\\"\", \"circle #id\" or \"circle x y [r]\", \"arrow #id \
            \\\"label\\\"\" or \"arrow x1 y1 x2 y2\", \"highlight #id\" or \"highlight x y w h\", \"clear\".", json!({
            "show": { "type": "string" },
            "coords": coords,
            "seconds": { "type": "number" }
        }), &["show"]),
        tool("hover", "Rest the mouse over an element or point; lists what appeared (tooltips, hover menus).", json!({
            "id": { "type": "integer" },
            "at": point,
            "coords": coords,
            "ms": { "type": "integer" }
        }), &[]),
        tool("clipboard", "Read the clipboard's text, or set it (text given).", json!({
            "text": { "type": "string" }
        }), &[]),
        tool("window", "Move, resize, snap, maximize, minimize or restore your window (or the one whose title contains \
            title); x, y, w, h in screen pixels.", json!({
            "action": { "type": "string", "enum": ["move", "resize", "place", "snap", "maximize", "minimize", "restore"] },
            "to": { "type": "string", "description": "snap: left, right, top, bottom, top-left, top-right, bottom-left, bottom-right, center" },
            "x": { "type": "integer" }, "y": { "type": "integer" }, "w": { "type": "integer" }, "h": { "type": "integer" },
            "title": { "type": "string" }
        }), &["action"]),
        tool("launch_app", "Open an app by name (Start menu search as fallback), a file, folder, ms-settings: page or \
            URL; returns once its window is up.", json!({
            "name": { "type": "string" }
        }), &["name"]),
        tool("focus_window", "Bring a window to the front by (part of) its title.", json!({
            "title": { "type": "string" }
        }), &["title"]),
        tool("set_value", "Set a slider (also hidden ones, e.g. YouTube's volume) to a number in its range (a time like \
            \"1:30\" is 90 s), or replace a text field's whole text, by element id. Reports the new level.", json!({
            "id": { "type": "integer" },
            "value": { "type": "string" }
        }), &["id", "value"]),
        tool("find_item", "Bring a list item into view by name, even far out of view (virtualized lists, big folders): \
            id of the list or one of its items; select true also selects it.", json!({
            "id": { "type": "integer" },
            "name": { "type": "string" },
            "select": { "type": "boolean" }
        }), &["id", "name"]),
        tool("read_text", "Read your window's text: a terminal's exact text, a page's or document's whole text, also \
            what is scrolled away, else OCR of the pixels. Long pages come in parts: pass the offset it gives.", json!({
            "offset": { "type": "integer" }
        }), &[]),
        tool("look", "Read the element table of your window (cheap, no picture).", json!({}), &[]),
        tool("see_screen", "Attach a screenshot of your window to the next screen (canvases, games, images, layout, \
            colours); boxes on it are numbered with element ids. zoom: an element id to see at full resolution.", json!({
            "zoom": { "type": "integer" }
        }), &[]),
        tool("wait", "Wait seconds, or better until text appears (until_text), is gone (until_gone), the pixels of an \
            area change (until_changed: element id or [x, y, w, h]), or the app is ready for input (until_ready).", json!({
            "seconds": { "type": "number" },
            "until_ready": { "type": "boolean" },
            "until_text": { "type": "string" },
            "until_gone": { "type": "string" },
            "until_changed": { "description": "element id or [x, y, w, h]" },
            "coords": coords
        }), &[]),
        tool("ask_user", "Ask the user and wait for the answer: only for what only they know (a password, a real \
            choice), never for permission they already gave.", json!({
            "question": { "type": "string" }
        }), &["question"]),
        tool("done", "Finish the task, or answer at once when no action on the PC is needed.", json!({
            "summary": { "type": "string", "description": "1-2 short plain sentences in the user's language: the result or answer, e.g. \"12 × 7 = 84.\"" },
            "success": { "type": "boolean", "description": "false if it could not be done" }
        }), &["summary", "success"]),
    ])
}

/// The only tool for small talk ("hi", "thanks"): Foxy answers in words and never touches the screen.
pub fn chat_schema() -> Value {
    let all = schema();
    Value::Array(all.as_array().into_iter().flatten().filter(|t| t["function"]["name"] == "done").cloned().collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn schema_is_well_formed() {
        let s = super::schema();
        let names: Vec<&str> = s.as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"click") && names.contains(&"done") && names.contains(&"see_screen"));
        let props = |name: &str| s.as_array().unwrap().iter().find(|t| t["function"]["name"] == name).unwrap()["function"]["parameters"]["properties"].clone();
        assert!(props("click")["modifiers"].is_object() && props("type_text")["paste"].is_object());
        assert!(names.contains(&"look"));
        let chat = super::chat_schema();
        assert_eq!(chat.as_array().unwrap().len(), 1, "small talk gets the done tool only");
        assert!(names.contains(&"set_value") && names.contains(&"read_text"));
        for name in ["drag", "draw", "guide", "hover", "clipboard", "window"] {
            assert!(names.contains(&name), "{name}");
        }
        assert!(props("type_text")["submit"].is_object() && props("click")["count"].is_object() && props("scroll")["horizontal"].is_object());
        for t in s.as_array().unwrap() {
            assert_eq!(t["function"]["parameters"]["type"], "object");
        }
    }
}
