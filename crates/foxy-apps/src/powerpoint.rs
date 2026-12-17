//! PowerPoint through its object model: add a slide with a title and a body, read back from the slide.

use anyhow::{Result, bail};

use crate::Outcome;
use crate::com::{App, Dispatch, POWERPOINT, Start, Var};

/// ppLayoutText: a title and a bulleted body.
const LAYOUT_TEXT: i32 = 2;
/// msoTrue (PowerPoint's own true).
const MSO_TRUE: i32 = -1;

/// The user's PowerPoint (it has one instance; with [`Start::Visible`] it is started if needed).
pub fn connect(start: Start) -> Result<App> {
    App::connect(POWERPOINT, start)
}

fn presentation(app: &App) -> Result<Dispatch> {
    let all = app.obj.obj("Presentations")?;
    match all.count()? {
        0 => all.obj_with("Add", vec![Var::int(MSO_TRUE)]),
        // A presentation without a window is never "active": take the newest one then.
        n => app.obj.obj("ActivePresentation").or_else(|_| all.item(n)),
    }
}

/// The text of a slide placeholder (1 = title, 2 = body).
fn placeholder(slide: &Dispatch, i: usize) -> Result<Dispatch> {
    slide.obj("Shapes")?.obj("Placeholders")?.item(i)?.obj("TextFrame")?.obj("TextRange")
}

/// Add a slide at the end of the active presentation (a new one if none is open). Lines of `body` become bullets.
pub fn add_slide(app: &App, title: &str, body: &str) -> Result<Outcome> {
    if title.trim().is_empty() && body.trim().is_empty() {
        bail!("the slide needs a title or a body");
    }
    let pres = presentation(app)?;
    let slides = pres.obj("Slides")?;
    let index = slides.count()? + 1;
    let slide = slides.obj_with("Add", vec![Var::int(index as i32), Var::int(LAYOUT_TEXT)])?;
    let body_text = body.replace("\r\n", "\r").replace('\n', "\r");
    placeholder(&slide, 1)?.put("Text", Var::str(title))?;
    placeholder(&slide, 2)?.put("Text", Var::str(&body_text))?;
    // Show the new slide; harmless if there is no window (hidden instance).
    let _ = pres.obj("Windows").and_then(|w| w.item(1)).and_then(|w| w.obj("View")).and_then(|v| v.call("GotoSlide", vec![Var::int(index as i32)]));
    let (got_title, got_body) = (placeholder(&slide, 1)?.text("Text")?, placeholder(&slide, 2)?.text("Text")?);
    if got_title != title || got_body != body_text {
        bail!("slide {index} shows title \"{got_title}\" and body \"{}\"", got_body.replace('\r', " / "));
    }
    Ok(Outcome::new(
        format!("added slide {index} \"{title}\" to {}", pres.text("Name")?),
        format!("read back slide {index}: title and {} body lines match", body_text.split('\r').count()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs only where PowerPoint is installed and not open (it has a single instance, shared with the user).
    #[test]
    fn powerpoint_slide_in_a_private_instance() {
        if !crate::com::installed(POWERPOINT.progid) || App::is_running(POWERPOINT) {
            eprintln!("PowerPoint is not installed or is in use: skipped");
            return;
        }
        let app = App::start_hidden(POWERPOINT).expect("start PowerPoint");
        let result = (|| -> Result<()> {
            // A window-less presentation (WithWindow = msoFalse) stays out of the user's sight.
            let pres = app.obj.obj("Presentations")?.obj_with("Add", vec![Var::int(0)])?;
            let out = add_slide(&app, "Foxes", "Fast\nCurious")?;
            assert!(out.check.contains("2 body lines"), "{}", out.check);
            pres.put("Saved", Var::int(MSO_TRUE))?;
            pres.call("Close", Vec::new())?;
            Ok(())
        })();
        app.quit_if_started();
        result.unwrap();
    }
}
