//! Outlook through its object model: write a draft and show it, read the newest inbox messages.
//!
//! Foxy never sends mail from here: there is no send function. The draft opens on screen and the user (or Foxy
//! clicking Send, which the guard asks about) sends it.

use std::path::Path;

use anyhow::{Result, bail};

use crate::Outcome;
use crate::com::{App, OUTLOOK, Start, Var};

/// olMailItem, olFolderInbox.
const MAIL_ITEM: i32 = 0;
const FOLDER_INBOX: i32 = 6;
/// Most inbox messages listed.
pub const INBOX_MAX: usize = 50;

/// The user's Outlook (Outlook has one instance; with [`Start::Visible`] it is started if needed).
pub fn connect(start: Start) -> Result<App> {
    App::connect(OUTLOOK, start)
}

/// What goes into a draft.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    /// Addresses separated by ";".
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    /// Full paths of files to attach.
    pub attachments: Vec<String>,
}

/// Create the draft, save it to Drafts and show it on screen. Never sends.
pub fn draft(app: &App, d: &Draft) -> Result<Outcome> {
    if d.to.trim().is_empty() && d.subject.trim().is_empty() && d.body.trim().is_empty() {
        bail!("the draft needs at least a recipient, a subject or a body");
    }
    if let Some(missing) = d.attachments.iter().find(|a| !Path::new(a.trim()).is_file()) {
        bail!("can't attach {missing}: no such file");
    }
    let mail = app.obj.call("CreateItem", vec![Var::int(MAIL_ITEM)])?.into_object()?;
    mail.put("To", Var::str(d.to.trim()))?;
    if !d.cc.trim().is_empty() {
        mail.put("CC", Var::str(d.cc.trim()))?;
    }
    mail.put("Subject", Var::str(&d.subject))?;
    mail.put("Body", Var::str(&d.body.replace("\r\n", "\n").replace('\n', "\r\n")))?;
    let attachments = mail.obj("Attachments")?;
    for path in &d.attachments {
        attachments.call("Add", vec![Var::str(path.trim())])?;
    }
    mail.call("Save", Vec::new())?;
    // Display(Modal = false): the window opens and Foxy carries on.
    mail.call("Display", vec![Var::bool(false)])?;
    // Read back what is not behind Outlook's address-book security prompt.
    let subject = mail.text("Subject")?;
    let attached = mail.obj("Attachments")?.count()?;
    if subject != d.subject || attached != d.attachments.len() {
        bail!("the draft shows subject \"{subject}\" and {attached} attachments");
    }
    Ok(Outcome::new(
        format!("the draft to {} is open on screen and saved in Drafts (not sent)", d.to.trim()),
        format!("read back: subject \"{subject}\", {attached} attachments"),
    ))
}

/// The newest `count` inbox messages: subject, sender, date, unread.
pub fn inbox(app: &App, count: usize) -> Result<Outcome> {
    let count = count.clamp(1, INBOX_MAX);
    let folder = app.obj.call("GetNamespace", vec![Var::str("MAPI")])?.into_object()?.call(
        "GetDefaultFolder",
        vec![Var::int(FOLDER_INBOX)],
    )?;
    let items = folder.into_object()?.obj("Items")?;
    items.call("Sort", vec![Var::str("[ReceivedTime]"), Var::bool(true)])?;
    let total = items.count()?;
    let mut lines = Vec::new();
    for i in 1..=total.min(count) {
        // Meeting requests and reports have no sender name; show what each item has.
        let Ok(item) = items.item(i) else { continue };
        let subject = item.text("Subject").unwrap_or_default();
        let from = item.text("SenderName").unwrap_or_default();
        let when = item.text("ReceivedTime").unwrap_or_default();
        let unread = item.get("UnRead").map(|v| v.truthy()).unwrap_or(false);
        lines.push(format!(
            "{i}. {}{} — {} ({when})",
            if unread { "[unread] " } else { "" },
            if subject.is_empty() { "(no subject)" } else { &subject },
            if from.is_empty() { "?" } else { &from },
        ));
    }
    Ok(Outcome::new(
        format!("inbox, newest {} of {total}:\n{}", lines.len(), lines.join("\n")),
        "read from Outlook just now".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Foxy must never send mail through the object model: sending stays a GUI step the guard asks about.
    #[test]
    fn never_calls_send() {
        let src = include_str!("outlook.rs");
        let code = src.split("#[cfg(test)]").next().unwrap();
        assert!(!code.contains(concat!("\"Se", "nd\"")));
    }

    #[test]
    fn refuses_missing_attachments_and_empty_drafts() {
        // No Outlook needed: these are checked before talking to it.
        let fake = App { obj: crate::com::Dispatch::create("Scripting.Dictionary").unwrap(), started: false };
        assert!(draft(&fake, &Draft::default()).is_err());
        let d = Draft { to: "a@example.invalid".into(), attachments: vec![r"C:\no\such\file.pdf".into()], ..Draft::default() };
        assert!(draft(&fake, &d).unwrap_err().to_string().contains("no such file"));
    }

    /// Opens a real draft window in the user's Outlook, then discards it. Run by hand:
    /// `cargo test -p foxy-apps outlook -- --ignored`.
    #[test]
    #[ignore]
    fn outlook_draft_opens_and_is_discarded() {
        if !crate::com::installed(OUTLOOK.progid) {
            eprintln!("Outlook is not installed: skipped");
            return;
        }
        let app = connect(Start::Never).expect("Outlook must be open for this test");
        let d = Draft {
            to: "foxy-test@example.invalid".into(),
            subject: format!("Foxy test draft {}", std::process::id()),
            body: "Draft made by a Foxy test; it is discarded right away.".into(),
            ..Draft::default()
        };
        let out = draft(&app, &d).unwrap();
        assert!(out.check.contains(&d.subject));
        // Find it again in the open inspector and throw it away (olDiscard = 1), then delete the saved copy.
        let mail = app.obj.obj("ActiveInspector").and_then(|i| i.obj("CurrentItem")).unwrap();
        assert_eq!(mail.text("Subject").unwrap(), d.subject);
        let _ = mail.call("Close", vec![Var::int(1)]);
        let _ = mail.call("Delete", Vec::new());
        println!("{}", inbox(&app, 3).unwrap().summary);
    }
}
