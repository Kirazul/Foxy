//! Instant commands: short, unambiguous requests ("scroll down", "next tab", "zoom in", "press ctrl+t", "type
//! hello", "open Notepad", "again", "a little more") in English, French, German and Spanish, run at once with no
//! model call. They become ordinary tool calls, so they go through the same guard, routes and checks as the
//! model's own. Anything less clear goes to the model.

use std::sync::Mutex;

use serde_json::{Value, json};

use crate::llm::ToolCall;

/// The last instant command, for "again" and "a little more".
static LAST: Mutex<Option<Vec<ToolCall>>> = Mutex::new(None);

fn call(name: &str, arguments: Value) -> ToolCall {
    ToolCall { id: format!("instant_{name}"), name: name.into(), arguments }
}

fn keys(k: &str) -> Vec<ToolCall> {
    vec![call("press_keys", json!({ "keys": k }))]
}

fn scroll(amount: i64) -> Vec<ToolCall> {
    vec![call("scroll", json!({ "amount": amount }))]
}

/// Lowercase words without politeness and Foxy's name; the original text after the verb is kept for typing.
fn clean(text: &str) -> String {
    let lower = text.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let mut s = format!(" {lower} ");
    for filler in [
        " foxy,", " foxy ", " please ", " pls ", " s'il te plaît ", " s'il te plait ", " stp ", " bitte ", " por favor ",
        " can you ", " could you ", " tu peux ", " peux-tu ", " kannst du ", " puedes ",
    ] {
        s = s.replace(filler, " ");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn any(s: &str, options: &[&str]) -> bool {
    options.contains(&s)
}

/// The text after a typing verb, as the user wrote it (case kept, quotes removed).
fn typed(original: &str, verbs: &[&str]) -> Option<String> {
    let lower = original.to_lowercase();
    for v in verbs {
        for prefix in [format!("{v} "), format!("foxy {v} "), format!("foxy, {v} ")] {
            if lower.starts_with(&prefix) {
                let rest = original[prefix.len()..].trim();
                let rest = rest.trim_matches(['"', '\'', '“', '”', '«', '»']).trim();
                return (!rest.is_empty() && rest.chars().count() <= 200).then(|| rest.to_string());
            }
        }
    }
    None
}

/// A key combination as people say it ("ctrl t", "control+shift+t", "strg+t", "entrée") in the form press_keys
/// takes, if every part is a key.
fn combo(s: &str) -> Option<String> {
    let parts: Vec<String> = s
        .split(['+', ' ', '-'])
        .filter(|p| !p.is_empty())
        .map(|p| match p {
            "control" | "strg" | "contrôle" => "ctrl".into(),
            "entrée" | "entree" | "eingabe" | "intro" | "return" => "enter".into(),
            "échap" | "echap" | "escape" => "esc".into(),
            "maj" | "umschalt" | "mayús" | "mayus" => "shift".into(),
            "espace" | "leertaste" | "espacio" => "space".into(),
            "suppr" | "entf" | "supr" => "delete".into(),
            "windows" | "win" => "win".into(),
            p => p.into(),
        })
        .collect();
    let known = |p: &str| {
        matches!(p, "ctrl" | "alt" | "shift" | "win" | "enter" | "esc" | "tab" | "space" | "delete" | "backspace" | "home" | "end" | "pageup" | "pagedown" | "up" | "down" | "left" | "right")
            || (p.len() == 1 && p.chars().all(|c| c.is_ascii_alphanumeric()))
            || (p.starts_with('f') && p[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)))
    };
    (!parts.is_empty() && parts.len() <= 4 && parts.iter().all(|p| known(p))).then(|| parts.join("+"))
}

/// The name to launch for a common app, by any of its usual names in the four languages.
fn known_app(name: &str) -> Option<&'static str> {
    const APPS: &[(&[&str], &str)] = &[
        (&["notepad", "bloc-notes", "bloc notes", "le bloc-notes", "editor", "den editor", "bloc de notas", "el bloc de notas"], "notepad"),
        (&["calculator", "the calculator", "calculatrice", "la calculatrice", "rechner", "den rechner", "taschenrechner", "calculadora", "la calculadora", "calc"], "calc"),
        (&["paint", "mspaint"], "mspaint"),
        (&["chrome", "google chrome"], "chrome"),
        (&["edge", "microsoft edge"], "msedge"),
        (&["firefox"], "firefox"),
        (&["file explorer", "explorer", "explorateur", "l'explorateur de fichiers", "explorateur de fichiers", "explorer", "datei-explorer", "explorador de archivos", "explorador"], "explorer"),
        (&["settings", "paramètres", "les paramètres", "réglages", "einstellungen", "die einstellungen", "configuración", "la configuración", "ajustes"], "ms-settings:"),
        (&["word", "microsoft word"], "winword"),
        (&["excel", "microsoft excel"], "excel"),
        (&["powerpoint"], "powerpnt"),
        (&["outlook"], "outlook"),
        (&["task manager", "gestionnaire des tâches", "le gestionnaire des tâches", "task-manager", "den task-manager", "administrador de tareas"], "taskmgr"),
        (&["terminal", "windows terminal"], "wt"),
        (&["spotify"], "Spotify"),
        (&["discord"], "Discord"),
        (&["teams", "microsoft teams"], "Teams"),
        (&["vs code", "vscode", "visual studio code"], "code"),
    ];
    let name = name.trim();
    APPS.iter().find(|(names, _)| names.contains(&name)).map(|(_, launch)| *launch)
}

/// The tool calls for `text`, if it is an instant command.
pub fn parse(text: &str) -> Option<Vec<ToolCall>> {
    let s = clean(text);
    let original = text.trim().trim_end_matches(['.', '!']);
    // Again, or a little more of the same.
    if any(&s, &["again", "do it again", "once more", "encore", "recommence", "encore une fois", "nochmal", "noch einmal", "otra vez", "de nuevo", "repite"]) {
        return LAST.lock().unwrap_or_else(|p| p.into_inner()).clone();
    }
    if any(&s, &["a little more", "a bit more", "more", "un peu plus", "encore un peu", "plus", "ein bisschen mehr", "noch ein bisschen", "mehr", "un poco más", "un poco mas", "más", "mas"]) {
        let last = LAST.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        // A little more scrolling is a smaller step; anything else is the same again.
        return Some(
            last.into_iter()
                .map(|mut c| {
                    if c.name == "scroll" {
                        let a = c.arguments["amount"].as_i64().unwrap_or(3);
                        c.arguments = json!({ "amount": (a / 2).max(1) * a.signum() });
                    }
                    c
                })
                .collect(),
        );
    }
    let calls = if any(&s, &["scroll down", "scroll", "go down", "descends", "défile", "défile vers le bas", "scrolle", "scroll runter", "runterscrollen", "nach unten scrollen", "scroll nach unten", "baja", "desplázate hacia abajo", "desplaza hacia abajo"]) {
        scroll(5)
    } else if any(&s, &["scroll up", "go up", "monte", "remonte", "défile vers le haut", "scroll hoch", "hochscrollen", "nach oben scrollen", "scroll nach oben", "sube", "desplázate hacia arriba", "desplaza hacia arriba"]) {
        scroll(-5)
    } else if any(&s, &["scroll a little", "scroll down a little", "scroll a bit", "descends un peu", "ein bisschen runter", "baja un poco"]) {
        scroll(2)
    } else if any(&s, &["scroll up a little", "scroll up a bit", "monte un peu", "remonte un peu", "ein bisschen hoch", "sube un poco"]) {
        scroll(-2)
    } else if any(&s, &["page down", "next page", "page suivante", "bild runter", "seite runter", "página siguiente", "avanzar página"]) {
        keys("pagedown")
    } else if any(&s, &["page up", "page précédente", "bild hoch", "seite hoch", "retroceder página"]) {
        keys("pageup")
    } else if any(&s, &["go to the top", "scroll to the top", "top of the page", "tout en haut", "en haut de la page", "ganz nach oben", "arriba del todo"]) {
        keys("home")
    } else if any(&s, &["go to the bottom", "scroll to the bottom", "bottom of the page", "tout en bas", "en bas de la page", "ganz nach unten", "abajo del todo"]) {
        keys("end")
    } else if any(&s, &["next tab", "onglet suivant", "nächster tab", "nächsten tab", "siguiente pestaña", "pestaña siguiente"]) {
        keys("ctrl+tab")
    } else if any(&s, &["previous tab", "last tab", "onglet précédent", "vorheriger tab", "vorherigen tab", "pestaña anterior"]) {
        keys("ctrl+shift+tab")
    } else if any(&s, &["new tab", "open a new tab", "nouvel onglet", "ouvre un nouvel onglet", "neuer tab", "neuen tab", "nueva pestaña", "abre una pestaña nueva", "abre una nueva pestaña"]) {
        keys("ctrl+t")
    } else if any(&s, &["close tab", "close this tab", "close the tab", "ferme l'onglet", "ferme cet onglet", "tab schließen", "schließ den tab", "cierra la pestaña", "cierra esta pestaña"]) {
        keys("ctrl+w")
    } else if any(&s, &["zoom in", "zoome", "zoomer", "agrandis", "vergrößern", "reinzoomen", "hineinzoomen", "acerca", "haz zoom", "ampliar", "amplía"]) {
        keys("ctrl+plus")
    } else if any(&s, &["zoom out", "dézoome", "dézoomer", "verkleinern", "rauszoomen", "herauszoomen", "aleja", "reducir zoom", "alejar"]) {
        keys("ctrl+minus")
    } else if any(&s, &["reset zoom", "zoom normal", "zoom 100", "réinitialise le zoom", "zoom zurücksetzen", "restablece el zoom"]) {
        keys("ctrl+0")
    } else if any(&s, &["go back", "back", "retour", "reviens en arrière", "page précédente", "zurück", "geh zurück", "atrás", "vuelve atrás", "volver"]) {
        keys("alt+left")
    } else if any(&s, &["go forward", "forward", "avance", "page suivante dans l'historique", "vorwärts", "adelante"]) {
        keys("alt+right")
    } else if any(&s, &["reload", "refresh", "reload the page", "refresh the page", "recharge", "actualise", "recharge la page", "actualise la page", "neu laden", "aktualisieren", "lade die seite neu", "recarga", "actualiza", "recarga la página"]) {
        keys("f5")
    } else if any(&s, &["undo", "annule", "annuler", "rückgängig", "deshacer", "deshaz"]) {
        keys("ctrl+z")
    } else if any(&s, &["redo", "rétablis", "wiederherstellen", "rehacer"]) {
        keys("ctrl+y")
    } else if any(&s, &["copy", "copy that", "copie", "copier", "kopieren", "kopiere", "copia", "copiar"]) {
        keys("ctrl+c")
    } else if any(&s, &["paste", "paste it", "colle", "coller", "einfügen", "füge ein", "pega", "pegar"]) {
        keys("ctrl+v")
    } else if any(&s, &["select all", "sélectionne tout", "tout sélectionner", "alles markieren", "markiere alles", "selecciona todo"]) {
        keys("ctrl+a")
    } else if let Some(k) = ["press ", "hit ", "appuie sur ", "tape sur ", "drück ", "drücke ", "pulsa ", "presiona "].iter().find_map(|v| s.strip_prefix(v)).and_then(combo) {
        keys(&k)
    } else if let Some(t) = typed(original, &["type", "tape", "tippe", "tipp", "teclea"]) {
        vec![call("type_text", json!({ "text": t }))]
    } else {
        let app = ["open ", "launch ", "start ", "ouvre ", "lance ", "öffne ", "starte ", "abre ", "inicia "].iter().find_map(|v| s.strip_prefix(v))?;
        let app = ["le ", "la ", "l'", "les ", "the ", "den ", "die ", "das ", "el ", "los "].iter().fold(app, |a, p| a.strip_prefix(p).unwrap_or(a));
        // One app by name; "open the first link" or "open Word and write…" need the model.
        let simple = app.split_whitespace().count() <= 3
            && !app.split_whitespace().any(|w| any(w, &["and", "et", "und", "y", "then", "puis", "dann", "luego", "first", "premier", "erste", "primer", "this", "ce", "cette", "diesen", "este", "link", "lien"]));
        // "my browser", "mon navigateur": the browser the user really uses (see `environment`).
        let name = simple.then(|| known_app(app).map(str::to_string).or_else(|| crate::environment::resolve_launch(app))).flatten()?;
        vec![call("launch_app", json!({ "name": name }))]
    };
    *LAST.lock().unwrap_or_else(|p| p.into_inner()) = Some(calls.clone());
    Some(calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Option<(String, Value)> {
        parse(text).map(|c| (c[0].name.clone(), c[0].arguments.clone()))
    }

    #[test]
    fn commands_in_four_languages() {
        for t in ["scroll down", "Descends", "scroll runter", "baja", "Foxy, scroll down please"] {
            assert_eq!(one(t), Some(("scroll".into(), json!({ "amount": 5 }))), "{t}");
        }
        for t in ["next tab", "onglet suivant", "nächster Tab", "siguiente pestaña"] {
            assert_eq!(one(t).unwrap().1, json!({ "keys": "ctrl+tab" }), "{t}");
        }
        for t in ["zoom in", "zoome", "vergrößern", "acerca"] {
            assert_eq!(one(t).unwrap().1, json!({ "keys": "ctrl+plus" }), "{t}");
        }
        assert_eq!(one("press ctrl+t").unwrap().1, json!({ "keys": "ctrl+t" }));
        assert_eq!(one("appuie sur entrée").unwrap().1, json!({ "keys": "enter" }));
        assert_eq!(one("drück strg+shift+t").unwrap().1, json!({ "keys": "ctrl+shift+t" }));
        assert_eq!(one("type Hello World").unwrap(), ("type_text".into(), json!({ "text": "Hello World" })));
        assert_eq!(one("tape \"Bonjour\"").unwrap().1, json!({ "text": "Bonjour" }));
        assert_eq!(one("open Notepad").unwrap().1, json!({ "name": "notepad" }));
        assert_eq!(one("ouvre la calculatrice").unwrap().1, json!({ "name": "calc" }));
        assert_eq!(one("öffne die Einstellungen").unwrap().1, json!({ "name": "ms-settings:" }));
        // Again, and a little more (one test: the last command is process-wide).
        assert!(parse("scroll down").is_some());
        assert_eq!(one("again").unwrap().1, json!({ "amount": 5 }));
        assert_eq!(one("un peu plus").unwrap().1, json!({ "amount": 2 }), "a little more scrolls less");
    }

    #[test]
    fn anything_less_clear_goes_to_the_model() {
        for t in [
            "scroll down until you find the price",
            "open the first link",
            "open Word and write a letter",
            "press the blue button",
            "écris un mail à mon patron",
            "what's on my screen",
            "hi",
            "type",
            "ouvre le dossier téléchargements et trie les fichiers",
        ] {
            assert!(parse(t).is_none(), "{t}");
        }
    }
}
