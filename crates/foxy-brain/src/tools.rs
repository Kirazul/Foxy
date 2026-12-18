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
        // Foxy's knowledge (built-in, the PC itself, the user's guides, the web) unless turned off.
        if crate::knowledge::enabled() {
            list.push(crate::knowledge::tool_schema());
            list.push(crate::knowledge::settings_schema());
        }
        list.push(tool(
            "run_workflow",
            "Replay a workflow that worked before (its id is shown with the plan), step by step: each step's control \
            is found again on the current screen and the screen is checked after it. It stops and hands back where \
            the screen differs, a value is missing or text must be typed; then continue yourself.",
            json!({
                "id": { "type": "string", "description": "the workflow id (8 characters)" },
                "value": { "type": "string", "description": "the value for {1}, e.g. the app or word of this request" }
            }),
            &["id"],
        ));
    }
    tools
}

/// The screen, mouse and keyboard tools.
fn pc_schema() -> Value {
    json!([
        tool("click", "Click an element by id (preferred), at screen coordinates x,y, at image_x,image_y (a point in the \
            latest screenshot, in image pixels), or at gx,gy (0-1000 grid over the window: canvases, games, boards).", json!({
            "id": { "type": "integer", "description": "element id from the latest screen" },
            "x": { "type": "integer" }, "y": { "type": "integer" },
            "image_x": { "type": "integer" }, "image_y": { "type": "integer" },
            "gx": { "type": "number" }, "gy": { "type": "number" },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "count": { "type": "integer", "description": "2 double-click (open, select a word), 3 triple-click (select a line)" },
            "hold_ms": { "type": "integer", "description": "long press: hold the button this long" },
            "modifiers": { "type": "string", "description": "keys held during the click, e.g. \"ctrl\", \"shift\", \"ctrl+shift\" (one atomic click: nothing stays held)" }
        }), &[]),
        tool("type_text", "Type text into a field (id) or the focused one. A line break inside the text is a new line \
            (never sends); to press Enter after the text (search, send, submit) set submit true. The result says if \
            the field was read back (verified) and never types twice.", json!({
            "text": { "type": "string" },
            "id": { "type": "integer" },
            "submit": { "type": "boolean", "description": "press Enter once the text is in" },
            "paste": { "type": "boolean", "description": "paste it through the clipboard (restored after): use for long text, over ~200 characters" },
            "method": { "type": "string", "enum": ["auto", "keys", "scancodes"], "description": "keys: real key presses only (autocomplete that needs keystrokes); scancodes: games and apps reading the raw keyboard" }
        }), &["text"]),
        tool("press_keys", "Press keys or shortcuts, e.g. \"enter\", \"ctrl+s\", \"alt+f4\", \"ctrl+l\". Space-separated for a sequence. \
            hold_ms holds one key or combo down that long (games: \"w\" for 1000 ms). To hold Shift or Ctrl during a click or drag, use their modifiers.", json!({
            "keys": { "type": "string" },
            "hold_ms": { "type": "integer" }
        }), &["keys"]),
        tool("scroll", "Scroll over an element (or the window centre), or at a point (at: [x, y] in coords). Positive \
            amount scrolls down (or right with horizontal).", json!({
            "id": { "type": "integer" },
            "amount": { "type": "integer", "description": "wheel notches, + down / - up" },
            "at": { "type": "array", "items": { "type": "number" } },
            "coords": { "type": "string", "enum": ["screen", "image", "grid"] },
            "horizontal": { "type": "boolean" }
        }), &["amount"]),
        tool("drag", "Drag with the mouse button held: sliders, files onto folders or other windows, selections, \
            window edges, game pieces (chess), cards, map panning. from and to are element ids or [x, y] points in \
            coords (screen pixels, image pixels of the latest screenshot, or a 0-1000 grid over the window); path adds \
            points in between. One smooth, real drag; the result says what changed.", json!({
            "from": { "description": "element id or [x, y]" },
            "to": { "description": "element id or [x, y]" },
            "path": { "type": "array", "items": { "type": "array", "items": { "type": "number" } } },
            "coords": { "type": "string", "enum": ["screen", "image", "grid"] },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "modifiers": { "type": "string", "description": "held during the drag, e.g. \"ctrl\" to copy, \"shift\"" },
            "speed": { "type": "string", "enum": ["fast", "normal", "slow"], "description": "fast for game pieces and sliders, slow for drag-and-drop between apps" },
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
        tool("guide", "Show the user where something is without clicking anything (\"how do I…\", \"where is…\"): marks \
            on Foxy's overlay for some seconds. One per line: \"point #id \\\"label\\\"\" or \"point x y \\\"label\\\"\", \"circle #id\" \
            or \"circle x y [r]\", \"arrow #id \\\"label\\\"\" or \"arrow x1 y1 x2 y2\", \"highlight #id\" or \"highlight x y w h\", \
            \"clear\".", json!({
            "show": { "type": "string" },
            "coords": { "type": "string", "enum": ["screen", "image", "grid"] },
            "seconds": { "type": "number" }
        }), &["show"]),
        tool("hover", "Rest the mouse over an element or point to open its tooltip or hover menu; the result lists \
            what appeared while hovering.", json!({
            "id": { "type": "integer" },
            "at": { "type": "array", "items": { "type": "number" } },
            "coords": { "type": "string", "enum": ["screen", "image", "grid"] },
            "ms": { "type": "integer" }
        }), &[]),
        tool("clipboard", "Read the clipboard's text, or put text on it (text given).", json!({
            "text": { "type": "string" }
        }), &[]),
        tool("window", "Move, resize, snap (left, right, top-left, …, center), maximize, minimize or restore the window \
            Foxy works in (or the one whose title contains title). x, y, w, h in screen pixels.", json!({
            "action": { "type": "string", "enum": ["move", "resize", "place", "snap", "maximize", "minimize", "restore"] },
            "to": { "type": "string", "description": "snap: left, right, top, bottom, top-left, top-right, bottom-left, bottom-right, center" },
            "x": { "type": "integer" }, "y": { "type": "integer" }, "w": { "type": "integer" }, "h": { "type": "integer" },
            "title": { "type": "string" }
        }), &["action"]),
        tool("launch_app", "Open an app (by name, e.g. \"notepad\", \"word\", \"spotify\"; falls back to Start menu search), \
            file, folder, settings page (ms-settings:...) or URL. Waits for its window to come up.", json!({
            "name": { "type": "string" }
        }), &["name"]),
        tool("focus_window", "Bring a window to the front by (part of) its title.", json!({
            "title": { "type": "string" }
        }), &["title"]),
        tool("set_value", "Set a slider (volume, seek bar, zoom, brightness…) to a level, or replace a text field's whole \
            text, by element id: no dragging, and it works on hidden elements (e.g. YouTube's Volume). For a slider give \
            a number in its range, shown as level=value[min..max] (a time like \"1:30\" means 90 seconds). Foxy reports \
            the new level.", json!({
            "id": { "type": "integer" },
            "value": { "type": "string" }
        }), &["id", "value"]),
        tool("read_text", "Read the text of the foreground window: a web page's or document's whole text, including \
            what is scrolled out of view (fast, exact), else OCR of the visible pixels (canvases, games, images). \
            Long pages come in parts: pass the offset it gives to read on.", json!({
            "offset": { "type": "integer", "description": "character to start from (default 0)" }
        }), &[]),
        tool("look", "Read the element table of the window you work in (cheap, no picture). Call it first when the \
            request is about what is on screen or you need element ids; acting tools bring the new screen anyway.", json!({}), &[]),
        tool("see_screen", "Attach a screenshot of the window you work in to the next screen, to look at what the \
            element table can't show (canvases, games, images, layout, colours). Boxes on it are numbered with element \
            ids. zoom with an id crops around that element at full resolution.", json!({
            "zoom": { "type": "integer", "description": "element id to look at closely" }
        }), &[]),
        tool("wait", "Wait for something: a number of seconds, or (better) until some text appears on screen \
            (until_text), until it is gone (until_gone: \"Loading\", a dialog), or until the pixels of an area change \
            (until_changed: element id or [x, y, w, h]; canvases, games, videos).", json!({
            "seconds": { "type": "number" },
            "until_text": { "type": "string" },
            "until_gone": { "type": "string" },
            "until_changed": { "description": "element id or [x, y, w, h]" },
            "coords": { "type": "string", "enum": ["screen", "image", "grid"] }
        }), &[]),
        tool("ask_user", "Ask the user a question and wait for the answer. Only for information only the user has \
            (a password, a choice between real options); never to ask permission for what they already asked.", json!({
            "question": { "type": "string" }
        }), &["question"]),
        tool("done", "Finish the task, or answer right away when the request needs no action on the PC. The summary is shown in Foxy's speech bubble: the result or the answer to the \
            user's question in 1-2 short, plain sentences in the language of the user's latest message (never the screen's); no markdown, no lists, no \"Done.\" prefix.", json!({
            "summary": { "type": "string", "description": "e.g. \"12 × 7 = 84.\" or \"Bluetooth is now on.\"" },
            "success": { "type": "boolean", "description": "false if the task could not be completed" }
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
