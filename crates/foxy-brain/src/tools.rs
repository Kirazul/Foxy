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
    // Typed app APIs (Office, files): only for the apps installed on this PC.
    if let Some(list) = tools.as_array_mut() {
        list.extend(foxy_apps::describe_available().into_iter().map(|t| t.schema));
    }
    tools
}

/// The screen, mouse and keyboard tools.
fn pc_schema() -> Value {
    json!([
        tool("click", "Click an element by id (preferred), at screen coordinates x,y, or at image_x,image_y: a point \
            in the latest screenshot, in image pixels (Foxy converts it to the screen).", json!({
            "id": { "type": "integer", "description": "element id from the latest screen" },
            "x": { "type": "integer" }, "y": { "type": "integer" },
            "image_x": { "type": "integer" }, "image_y": { "type": "integer" },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "double": { "type": "boolean" },
            "modifiers": { "type": "string", "description": "keys held during the click, e.g. \"ctrl\", \"shift\", \"ctrl+shift\" (one atomic click: nothing stays held)" }
        }), &[]),
        tool("type_text", "Type text into a field (id) or the focused one. Use \\n for Enter. The result says if the \
            field was read back (verified).", json!({
            "text": { "type": "string" },
            "id": { "type": "integer" },
            "paste": { "type": "boolean", "description": "paste it through the clipboard (restored after): use for long text, over ~200 characters" }
        }), &["text"]),
        tool("press_keys", "Press keys or shortcuts, e.g. \"enter\", \"ctrl+s\", \"alt+f4\", \"ctrl+l\". Space-separated for a sequence.", json!({
            "keys": { "type": "string" }
        }), &["keys"]),
        tool("scroll", "Scroll over an element (or the window centre). Positive amount scrolls down.", json!({
            "id": { "type": "integer" },
            "amount": { "type": "integer", "description": "wheel notches, + down / - up" }
        }), &["amount"]),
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
        tool("wait", "Wait for something: a number of seconds, or (better) until some text appears on screen, e.g. \
            after starting a slow app, loading a page or a download.", json!({
            "seconds": { "type": "number" },
            "until_text": { "type": "string" }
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
        for t in s.as_array().unwrap() {
            assert_eq!(t["function"]["parameters"]["type"], "object");
        }
    }
}
