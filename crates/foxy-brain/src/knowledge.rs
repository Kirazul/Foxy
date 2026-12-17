//! Built-in know-how about common Windows apps: the fastest shortcuts, French label names and known pitfalls.
//!
//! The agent sends an app's tips once per task, the first time that app is in front (see `agent::app_tips`).
//! They are not in the system prompt, which stays byte-stable for prompt caching, and a task only pays for the
//! apps it actually uses. General Windows know-how is in the system prompt (`prompt::SYSTEM`).
//!
//! Only facts checked against current Windows 11 and current app versions belong here: fewer, correct tips beat
//! many shaky ones. Each app's tips stay under 650 characters (~150 tokens; checked by a test).

/// Tips for one app, or for a family of apps that work the same way (web browsers).
pub struct App {
    /// Short display name; also the key for "already sent in this task".
    pub name: &'static str,
    /// Lowercase executable names of the window's process.
    pub exes: &'static [&'static str],
    /// Terse tips, one line each.
    pub tips: &'static [&'static str],
}

impl App {
    /// The tips as a bullet list.
    pub fn text(&self) -> String {
        self.tips.iter().map(|t| format!("- {t}")).collect::<Vec<_>>().join("\n")
    }
}

/// Window classes of Explorer's desktop and taskbar (the file manager is `CabinetWClass`).
const DESKTOP_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// Packaged (UWP) apps whose top-level window belongs to ApplicationFrameHost.exe, found by window title instead.
const FRAME_HOST_TITLES: &[(&str, &str)] =
    &[("calculatrice", "Calculator"), ("calculator", "Calculator"), ("paramètres", "Settings"), ("settings", "Settings")];

/// The tips for the window in front, if Foxy knows the app. `process` is the exe name (any case).
pub fn lookup(process: &str, window_class: &str, window_title: &str) -> Option<&'static App> {
    let exe = process.trim().to_lowercase();
    let name = match exe.as_str() {
        "" => return None,
        "explorer.exe" if DESKTOP_CLASSES.contains(&window_class) => "Desktop and taskbar",
        "applicationframehost.exe" => {
            let title = window_title.trim().to_lowercase();
            FRAME_HOST_TITLES.iter().find(|(t, _)| *t == title).map(|(_, n)| *n)?
        }
        _ => return APPS.iter().find(|a| a.exes.contains(&exe.as_str())),
    };
    APPS.iter().find(|a| a.name == name)
}

/// Web sites Foxy knows, found by a fragment of the browser's window title (lowercase) when a browser is in front.
const SITE_TITLES: &[(&str, &str)] = &[
    ("youtube", "YouTube"),
    ("netflix", "Netflix"),
    ("gmail", "Gmail"),
    ("- google search", "Google Search"),
    ("- recherche google", "Google Search"),
    ("google docs", "Google Docs and Sheets"),
    ("google sheets", "Google Docs and Sheets"),
];

/// The tips for the web site shown in the browser in front, if Foxy knows it (sent in addition to the browser's).
pub fn lookup_site(process: &str, window_title: &str) -> Option<&'static App> {
    let exe = process.trim().to_lowercase();
    if !APPS[0].exes.contains(&exe.as_str()) {
        return None;
    }
    let title = window_title.to_lowercase();
    let name = SITE_TITLES.iter().find(|(t, _)| title.contains(t)).map(|(_, n)| *n)?;
    SITES.iter().find(|s| s.name == name)
}

/// Site tips (`exes` is empty: they are found by window title, see `lookup_site`).
pub const SITES: &[App] = &[
    App {
        name: "YouTube",
        exes: &[],
        tips: &[
            "Keys work when no text box has focus (press esc first if you typed in the search box).",
            "k play/pause, m mute/unmute, f full screen (esc leaves), j / l back / forward 10 s, c captions, shift+n next video.",
            "Volume level: up / down arrows change it 5% per press, but only while the PLAYER has focus: click the video once (that pauses it), press k to resume, then press up/down as often as needed.",
            "The PC's own volume is different: press_keys \"volumedown\" / \"volumeup\" (2% per press) or \"volumemute\".",
            "Search: press / (or click the search box), type_text \"words\\n\". Ads: a \"Skip\" / \"Ignorer\" button appears after 5 s.",
        ],
    },
    App {
        name: "Netflix",
        exes: &[],
        tips: &[
            "Player keys: space play/pause, f full screen (esc leaves), m mute, up / down volume, left / right 10 s back / forward.",
            "Move the mouse over the video to show the controls (Next episode, audio and subtitles button).",
        ],
    },
    App {
        name: "Gmail",
        exes: &[],
        tips: &[
            "Keyboard shortcuts are OFF by default: click buttons instead (Compose = \"Nouveau message\" in French).",
            "New mail: click Compose, type the address in To then press tab, type the subject, tab, type the body, then ctrl+enter sends (works without shortcuts).",
            "Search mail: click the search box at the top, type_text \"from:name subject words\\n\".",
        ],
    },
    App {
        name: "Google Search",
        exes: &[],
        tips: &[
            "To answer a question, read the results (read_text) instead of opening pages: the answer box and snippets are often enough.",
            "Open a result by clicking its title link. Sponsored results come first: skip them unless asked.",
        ],
    },
    App {
        name: "Google Docs and Sheets",
        exes: &[],
        tips: &[
            "The document is a canvas: type_text types at the cursor; ctrl+a, ctrl+c, ctrl+v, ctrl+z work as usual.",
            "Sheets: click a cell or use the Name box (top left) to jump, e.g. type \"B12\\n\"; enter goes down, tab goes right.",
            "Menus have a search: alt+/ opens it, then type the command name (e.g. \"word count\").",
        ],
    },
];

pub const APPS: &[App] = &[
    App {
        name: "Web browser",
        exes: &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe"],
        tips: &[
            "Go to a site or search: press_keys \"ctrl+l\", then type_text \"example.com\\n\" (or search words + \\n). Faster than clicking.",
            "launch_app \"https://...\" opens the DEFAULT browser, which may not be this one; in this window use ctrl+l or ctrl+t.",
            "ctrl+t new tab, ctrl+w close tab, ctrl+shift+t reopen it, ctrl+tab / ctrl+shift+tab next / previous tab, ctrl+1…8 tab N.",
            "alt+left / alt+right back / forward, f5 reload, ctrl+f find in page (esc closes), ctrl+h history, ctrl+j downloads.",
            "Private window: ctrl+shift+n (Firefox: ctrl+shift+p).",
            "Long pages: scroll, ctrl+f or read_text.",
        ],
    },
    App {
        name: "File Explorer",
        exes: &["explorer.exe"],
        tips: &[
            "ctrl+l focuses the address bar: type_text a path or shell: folder + \\n (e.g. \"shell:downloads\"). launch_app with a folder path also opens it.",
            "ctrl+f (or f3) search box, f2 rename, ctrl+shift+n new folder, alt+enter properties, alt+up parent folder, alt+left back, ctrl+t new tab.",
            "Typing letters in the file list jumps to a matching name; enter opens it. ctrl+shift+6 Details view.",
            "Right-click menus are short: \"Afficher d'autres options\" (Show more options) or shift+f10 gives the full menu. .zip: right-click > Extraire tout.",
            "Delete sends to the Corbeille (asks first). Nav pane: Accueil, Bureau, Téléchargements, Documents, Images, Ce PC.",
        ],
    },
    App {
        name: "Desktop and taskbar",
        exes: &[],
        tips: &[
            "This is the desktop or the taskbar: open things with launch_app and switch windows with focus_window.",
            "Desktop icons are list items: double-click one, or click it and press enter.",
            "win+1 … win+9 open or switch to the Nth app pinned on the taskbar; win+a quick settings (Wi-Fi, Bluetooth, volume).",
            "Never press alt+f4 here: on the desktop it opens the shut-down dialog.",
        ],
    },
    App {
        name: "Start menu and search",
        exes: &["searchhost.exe", "startmenuexperiencehost.exe"],
        tips: &[
            "Typing searches at once; enter opens the top result (Meilleure correspondance). esc closes Start.",
            "launch_app is faster and more reliable than searching in Start; use Start only to find something by name.",
            "Typing a command line here and pressing enter runs it, so the guard checks it.",
        ],
    },
    App {
        name: "Notepad",
        exes: &["notepad.exe"],
        tips: &[
            "Notepad reopens the tabs of the last session: press ctrl+n for a fresh tab instead of typing into old text.",
            "Type the whole text with one type_text (\\n for new lines). ctrl+a then type_text replaces everything.",
            "ctrl+s save, ctrl+shift+s Enregistrer sous, ctrl+o open, ctrl+w close tab, ctrl+f find, ctrl+h replace, f5 inserts the time and date.",
            "Closing an unsaved tab asks: Enregistrer / Ne pas enregistrer / Annuler.",
        ],
    },
    App {
        name: "Calculator",
        exes: &["calculatorapp.exe", "calculator.exe"],
        tips: &[
            "Type the whole calculation with ONE type_text and end with \\n, e.g. \"125*4-3\\n\". Never click the digit buttons one by one.",
            "Standard mode calculates left to right (2+3*4 gives 20); for operator precedence or parentheses switch to Scientific first (alt+2).",
            "French decimals use ',' (type \"2,5\"). esc clears all (C), delete clears the entry (CE), backspace erases one digit.",
            "The result is in the display element (its name contains the number, e.g. \"L'affichage est 497\"): read it from the table.",
            "Modes: alt+1 Standard, alt+2 Scientifique, alt+3 Graphique, alt+4 Programmeur, alt+5 Calcul de date.",
        ],
    },
    App {
        name: "Settings",
        exes: &["systemsettings.exe"],
        tips: &[
            "Fastest: launch_app \"ms-settings:<page>\" goes straight to a page (list in the system prompt).",
            "Otherwise use the search box \"Rechercher un paramètre\" at the top left, or the categories on the left: Système, Bluetooth et appareils, Réseau et Internet, Personnalisation, Applications, Comptes, Heure et langue, Accessibilité, Confidentialité et sécurité, Windows Update.",
            "Toggles show Activé / Désactivé; click the toggle itself. Changes apply at once, there is no Save button.",
        ],
    },
    App {
        name: "Word",
        exes: &["winword.exe"],
        tips: &[
            "ctrl+n new blank document (also from the start screen). f12 opens the classic Enregistrer sous dialog; ctrl+f12 the Open dialog.",
            "French Word: ctrl+g Gras (bold), ctrl+i italique, ctrl+u souligné; ctrl+a select all, ctrl+h Remplacer, ctrl+z undo.",
            "type_text writes at the cursor; \\n starts a new paragraph; typing replaces any selected text.",
            "Ribbon tabs: Fichier, Accueil, Insertion, Mise en page, Références, Révision, Affichage.",
            "Closing with unsaved changes asks Enregistrer / Ne pas enregistrer / Annuler.",
        ],
    },
    App {
        name: "Excel",
        exes: &["excel.exe"],
        tips: &[
            "French Excel: French function names and ';' between arguments, ',' for decimals: =SOMME(A1:A10), =MOYENNE(B2:B9), =SI(A1>10;\"oui\";\"non\"), =NB.SI(A:A;\"x\").",
            "Go to a cell: f5 (Atteindre), type_text \"B12\\n\"; or type it in the Zone Nom box left of the formula bar.",
            "Fill cells by typing: \\t moves right, \\n moves down (e.g. type_text \"Nom\\tPrix\\n\"). f2 edits the cell, esc cancels the edit.",
            "ctrl+home goes to A1, ctrl+arrow jumps to the edge of the data, ctrl+pagedown / ctrl+pageup next / previous sheet. f12 Enregistrer sous.",
        ],
    },
    App {
        name: "PowerPoint",
        exes: &["powerpnt.exe"],
        tips: &[
            "ctrl+m new slide. f5 starts the slideshow from the start, shift+f5 from the current slide, esc ends it.",
            "Click a placeholder (\"Cliquez pour ajouter un titre\", \"Cliquez pour ajouter du texte\") then type_text; esc leaves the text box.",
            "The slide thumbnails are on the left. f12 Enregistrer sous. Tabs: Fichier, Accueil, Insertion, Création, Transitions, Animations, Diaporama.",
        ],
    },
    App {
        name: "Outlook",
        exes: &["olk.exe", "outlook.exe"],
        tips: &[
            "New mail: ctrl+n (from Mail). Fill À (To), then Objet (Subject), then the body; press tab after an address so it resolves.",
            "ctrl+r reply, ctrl+shift+r reply all, ctrl+f forward; ctrl+1 Mail, ctrl+2 Calendar.",
            "Sending (Envoyer, ctrl+enter, alt+s) and delete are checked by the guard: only send what the user asked, to whom they named.",
            "Folders: Boîte de réception, Éléments envoyés, Brouillons, Courrier indésirable, Éléments supprimés. Use the Rechercher box at the top.",
        ],
    },
    App {
        name: "Teams",
        exes: &["ms-teams.exe", "teams.exe"],
        tips: &[
            "ctrl+e jumps to the search box: type a person or chat name, then pick the result.",
            "In a chat, enter sends (shift+enter for a new line); check the chat header shows the right person first.",
            "In a call: ctrl+shift+m mute/unmute, ctrl+shift+o camera on/off, ctrl+shift+h hang up.",
        ],
    },
    App {
        name: "Discord",
        exes: &["discord.exe"],
        tips: &[
            "ctrl+k quick switcher: type a server, channel or friend name + \\n to jump there.",
            "enter sends the message (shift+enter for a new line).",
            "ctrl+shift+m mute mic, ctrl+shift+d deafen, alt+up / alt+down previous / next channel, esc marks the channel read.",
        ],
    },
    App {
        name: "Slack",
        exes: &["slack.exe"],
        tips: &[
            "ctrl+k jumps to any channel or person: type the name + \\n.",
            "enter sends (shift+enter for a new line); alt+up / alt+down previous / next channel; esc marks the channel read.",
        ],
    },
    App {
        name: "WhatsApp / Telegram",
        exes: &["whatsapp.exe", "whatsapp.root.exe", "telegram.exe"],
        tips: &[
            "Find a chat with the Rechercher (Search) box above the chat list: type the name, then click the right result.",
            "Type in the message box at the bottom; enter sends (shift+enter for a new line).",
            "Before sending, check the chat header shows the person the user named.",
        ],
    },
    App {
        name: "Spotify",
        exes: &["spotify.exe"],
        tips: &[
            "Media keys work whatever window is in front: press_keys \"playpause\", \"nexttrack\", \"prevtrack\", \"volumeup\", \"volumedown\", \"mute\".",
            "In Spotify: space play/pause (outside text fields), ctrl+right / ctrl+left next / previous, ctrl+up / ctrl+down volume.",
            "To play something: type in the Rechercher (Search) box at the top, then double-click the track.",
        ],
    },
    App {
        name: "VS Code",
        exes: &["code.exe"],
        tips: &[
            "ctrl+p open a file by name, ctrl+shift+p command palette (type a command + \\n), ctrl+g go to line, ctrl+shift+f search in files.",
            "ctrl+n new file, ctrl+s save, ctrl+b toggle the side bar, press_keys \"ctrl+k ctrl+o\" open a folder.",
            "Auto-indent and auto-closing brackets/quotes change typed code: after typing several lines, check the result and fix extra ) ] } or indentation.",
        ],
    },
    App {
        name: "Paint",
        exes: &["mspaint.exe"],
        tips: &[
            "ctrl+n new, ctrl+o open, f12 Enregistrer sous (pick the format there), ctrl+e image properties (canvas size), ctrl+w Redimensionner.",
            "ctrl+a select all, ctrl+v paste an image from the clipboard, ctrl+z undo.",
            "Drawing lines or shapes needs dragging, which Foxy's tools cannot do: say so instead of trying.",
        ],
    },
    App {
        name: "Photos",
        exes: &["photos.exe", "microsoft.photos.exe"],
        tips: &[
            "right / left arrow next / previous photo, ctrl+r rotate. Open a specific image with launch_app and its path.",
            "delete moves the photo to the Corbeille (the guard asks first).",
        ],
    },
    App {
        name: "Task Manager",
        exes: &["taskmgr.exe"],
        tips: &[
            "Pages on the left: Processus, Performances, Historique des applications, Applications de démarrage, Utilisateurs, Détails, Services.",
            "Type in the search box at the top to filter processes by name. Processus shows CPU, Mémoire, Disque, Réseau per app.",
            "Fin de tâche (End task) only for an app the user named: ending system processes can crash Windows.",
        ],
    },
    App {
        name: "Terminal",
        exes: &["windowsterminal.exe", "powershell.exe", "pwsh.exe", "cmd.exe", "openconsole.exe"],
        tips: &[
            "enter runs a command and always needs the user's approval: run only what the user asked for, never destructive commands.",
            "Read the output in the table; if it is missing, use read_text.",
            "ctrl+c stops a running command (it copies when text is selected). Windows Terminal: ctrl+shift+t new tab, ctrl+shift+w close tab, ctrl+tab next tab.",
            "PowerShell chains commands with ';' (cmd uses '&').",
        ],
    },
    App {
        name: "Snipping Tool",
        exes: &["snippingtool.exe"],
        tips: &[
            "win+shift+s starts a snip at once; the capture goes to the clipboard.",
            "Foxy cannot drag a rectangle: pick the mode Fenêtre (Window) and click the window, or Plein écran (Full screen).",
            "ctrl+n new snip, ctrl+s save, ctrl+c copy.",
        ],
    },
    App {
        name: "Obsidian",
        exes: &["obsidian.exe"],
        tips: &[
            "ctrl+o quick switcher: type a note name + \\n (shift+enter creates it if missing). ctrl+p command palette, ctrl+n new note.",
            "ctrl+shift+f search all notes, ctrl+e toggle reading / editing view, ctrl+, settings.",
            "Notes are Markdown: type_text the content (\\n for new lines).",
        ],
    },
    App {
        name: "Steam",
        exes: &["steam.exe", "steamwebhelper.exe"],
        tips: &[
            "Steam's window is web-rendered: if the table is thin, use read_text.",
            "launch_app \"steam://open/games\" opens the Library; launch_app \"steam://rungameid/<appid>\" starts an installed game.",
            "The Library search box (top left) filters games; JOUER (Play) starts the selected one. Never buy or install unless asked.",
        ],
    },
    App {
        name: "VLC",
        exes: &["vlc.exe"],
        tips: &[
            "space play/pause, f full screen (esc leaves), ctrl+o open a file, m mute, ctrl+up / ctrl+down volume, n / p next / previous, s stop.",
            "Seek: shift+right / shift+left 3 s, alt+right / alt+left 10 s, ctrl+right / ctrl+left 1 min. t shows the time.",
        ],
    },
    App {
        name: "Acrobat / PDF",
        exes: &["acrobat.exe", "acrord32.exe"],
        tips: &[
            "Page text is often missing from the table: use read_text for the visible page.",
            "ctrl+f find, ctrl+shift+n go to page, home / end first / last page, ctrl+0 fit page, ctrl+l full screen (esc leaves).",
            "ctrl+shift+s Enregistrer sous, ctrl+p print.",
        ],
    },
    App {
        name: "Archive manager",
        exes: &["winrar.exe", "7zfm.exe"],
        tips: &[
            "Browse an archive like a folder: enter opens, backspace goes up.",
            "WinRAR: alt+e Extraire vers (extract to a folder), alt+a add files. 7-Zip: the Extraire button.",
            "For a .zip, File Explorer's right-click > Extraire tout works without these apps.",
        ],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Upper bound on one app's tips, in characters, to keep the per-app cost small.
    const MAX_TIPS_CHARS: usize = 650;

    #[test]
    fn lookup_ignores_case_and_spaces() {
        assert_eq!(lookup("CHROME.EXE", "", "").unwrap().name, "Web browser");
        assert_eq!(lookup(" msedge.exe ", "", "").unwrap().name, "Web browser");
        assert_eq!(lookup("WINWORD.EXE", "", "").unwrap().name, "Word");
        assert_eq!(lookup("CalculatorApp.exe", "", "").unwrap().name, "Calculator");
    }

    #[test]
    fn unknown_apps_have_no_tips() {
        assert!(lookup("mygame.exe", "", "").is_none());
        assert!(lookup("", "", "").is_none());
        assert!(lookup("ApplicationFrameHost.exe", "", "Some other app").is_none());
    }

    #[test]
    fn explorer_desktop_and_frame_host_apps_are_told_apart() {
        assert_eq!(lookup("explorer.exe", "CabinetWClass", "Téléchargements").unwrap().name, "File Explorer");
        assert_eq!(lookup("explorer.exe", "Shell_TrayWnd", "").unwrap().name, "Desktop and taskbar");
        assert_eq!(lookup("explorer.exe", "Progman", "Program Manager").unwrap().name, "Desktop and taskbar");
        assert_eq!(lookup("ApplicationFrameHost.exe", "ApplicationFrameWindow", "Calculatrice").unwrap().name, "Calculator");
        assert_eq!(lookup("ApplicationFrameHost.exe", "ApplicationFrameWindow", "Paramètres").unwrap().name, "Settings");
    }

    #[test]
    fn every_entry_is_small_unique_and_well_formed() {
        let mut names = std::collections::HashSet::new();
        let mut exes = std::collections::HashSet::new();
        for app in APPS {
            assert!(names.insert(app.name), "duplicate app name {}", app.name);
            for exe in app.exes {
                assert!(exes.insert(*exe), "{exe} is listed twice");
                assert_eq!(*exe, exe.to_lowercase(), "exe names must be lowercase");
                assert!(exe.ends_with(".exe"));
            }
            assert!((2..=8).contains(&app.tips.len()), "{} has {} tips", app.name, app.tips.len());
            let size = app.text().chars().count();
            assert!(size <= MAX_TIPS_CHARS, "{} tips are {size} characters", app.name);
        }
        // Entries matched by class or title rather than exe must exist under the names lookup uses.
        for (_, name) in FRAME_HOST_TITLES {
            assert!(APPS.iter().any(|a| a.name == *name));
        }
        assert!(APPS.iter().any(|a| a.name == "Desktop and taskbar"));
        for site in SITES {
            assert!(names.insert(site.name), "duplicate name {}", site.name);
            assert!(site.exes.is_empty());
            assert!((2..=8).contains(&site.tips.len()), "{} has {} tips", site.name, site.tips.len());
            let size = site.text().chars().count();
            assert!(size <= MAX_TIPS_CHARS, "{} tips are {size} characters", site.name);
        }
        for (t, name) in SITE_TITLES {
            assert_eq!(*t, t.to_lowercase());
            assert!(SITES.iter().any(|s| s.name == *name), "no tips for {name}");
        }
    }

    #[test]
    fn sites_are_found_by_browser_title() {
        assert_eq!(lookup_site("chrome.exe", "Lofi beats - YouTube - Google Chrome").unwrap().name, "YouTube");
        assert_eq!(lookup_site("msedge.exe", "chat - Recherche Google et 2 pages de plus").unwrap().name, "Google Search");
        assert!(lookup_site("notepad.exe", "youtube.txt - Bloc-notes").is_none(), "only in a browser");
        assert!(lookup_site("chrome.exe", "Nouvel onglet - Google Chrome").is_none());
    }
}
