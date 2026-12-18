//! What an app is built with (its UI technology), and how Foxy should see and drive it.
//!
//! [`Eyes::app_tech`] gathers cheap facts about a window — its class and its child windows' classes and processes,
//! the UI Automation `FrameworkId`s, the modules its process loaded, marker files next to its exe — and
//! [`classify`] turns them into a [`Tech`] with the evidence. Each technology maps to a [`Strategy`]: how to
//! perceive it (the UIA tree, a web tree, pixels only, the console buffer), whether the keyboard beats the mouse,
//! how to switch its accessibility on, and its known quirks. Results are cached per exe version and window class.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use foxy_core::Scene;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32,
};
use windows::Win32::UI::Accessibility::{TreeScope_Children, TreeScope_Element, UIA_FrameworkIdPropertyId};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETOBJECT,
};
use windows::core::BOOL;

use crate::uia::Eyes;
use crate::win::{class_name, hwnd, pid_of, process_name, process_path};

/// A UI technology. `name()` is what the model and the detection table show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tech {
    /// Classic Win32 controls (dialogs, common controls).
    Win32,
    /// MFC (classic controls in `Afx:` windows).
    Mfc,
    /// Delphi / C++Builder VCL.
    Vcl,
    /// .NET Windows Forms.
    WinForms,
    /// .NET WPF.
    Wpf,
    /// Avalonia UI.
    Avalonia,
    /// UWP / Windows Store XAML (CoreWindow in ApplicationFrameHost).
    Uwp,
    /// WinUI 3 / Windows App SDK (also .NET MAUI on Windows).
    WinUi3,
    /// Explorer's DirectUI views (file lists, the shell).
    DirectUi,
    /// A Chromium browser (Chrome, Edge, Brave, Opera, Vivaldi, Arc…).
    Chromium,
    /// A Gecko browser or app (Firefox, Zen, LibreWolf, Thunderbird).
    Gecko,
    /// An Electron app (VS Code, Discord, Obsidian, Claude…): a web page in a Chromium shell.
    Electron,
    /// Chromium Embedded Framework (Spotify, Steam, Battle.net…).
    Cef,
    /// A native app hosting Edge WebView2 (new Outlook, Teams, Widgets…).
    WebView2,
    Qt,
    Gtk,
    /// Tcl/Tk (Python IDLE, Git GUI).
    Tk,
    Flutter,
    /// Java Swing / AWT (Java Access Bridge for accessibility).
    Java,
    /// JavaFX.
    JavaFx,
    /// Eclipse SWT.
    Swt,
    /// A game or 3D app (DirectX, Vulkan, OpenGL; Unity, Unreal, SDL…): pixels only.
    Game,
    /// A classic console window (conhost).
    Console,
    /// Windows Terminal.
    WindowsTerminal,
    /// Another terminal emulator (mintty, Alacritty, WezTerm…).
    Terminal,
    /// A remote desktop or virtual machine viewer: everything inside is pixels.
    Remote,
    Unknown,
}

impl Tech {
    pub fn name(self) -> &'static str {
        match self {
            Tech::Win32 => "Win32",
            Tech::Mfc => "MFC",
            Tech::Vcl => "Delphi VCL",
            Tech::WinForms => "WinForms",
            Tech::Wpf => "WPF",
            Tech::Avalonia => "Avalonia",
            Tech::Uwp => "UWP XAML",
            Tech::WinUi3 => "WinUI 3",
            Tech::DirectUi => "DirectUI",
            Tech::Chromium => "Chromium browser",
            Tech::Gecko => "Gecko",
            Tech::Electron => "Electron",
            Tech::Cef => "CEF",
            Tech::WebView2 => "WebView2",
            Tech::Qt => "Qt",
            Tech::Gtk => "GTK",
            Tech::Tk => "Tk",
            Tech::Flutter => "Flutter",
            Tech::Java => "Java Swing/AWT",
            Tech::JavaFx => "JavaFX",
            Tech::Swt => "SWT",
            Tech::Game => "game / 3D",
            Tech::Console => "console (conhost)",
            Tech::WindowsTerminal => "Windows Terminal",
            Tech::Terminal => "terminal emulator",
            Tech::Remote => "remote desktop / VM",
            Tech::Unknown => "unknown",
        }
    }

    /// The app shows web content (its UI tree is a page's accessibility tree).
    pub fn is_web(self) -> bool {
        matches!(self, Tech::Chromium | Tech::Gecko | Tech::Electron | Tech::Cef | Tech::WebView2)
    }

    /// Everything inside is pixels: the UI Automation table can't help.
    pub fn pixels_only(self) -> bool {
        matches!(self, Tech::Game | Tech::Remote)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Tech::Console | Tech::WindowsTerminal | Tech::Terminal)
    }
}

/// How Foxy perceives an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Perception {
    /// The UI Automation table.
    Tree,
    /// The UI Automation table of a web page (Chromium/Gecko accessibility tree).
    WebTree,
    /// Exact text of the terminal (console buffer or the terminal's text pattern), plus the table for its chrome.
    Console,
    /// Screenshots and OCR only.
    Pixels,
}

/// How an app's accessibility gets switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// On by default.
    None,
    /// Chromium render widgets build their tree when a UIA client asks them (`WM_GETOBJECT`), done on every look.
    Chromium,
    /// The toolkit turns accessibility on when its top window gets `WM_GETOBJECT` (Qt, Gecko, GTK): no restart.
    Ask,
    /// Needs a bridge that is off by default (Java Access Bridge): `jabswitch -enable`, then restart the app.
    Bridge,
    /// Nothing to switch on (pixels).
    Never,
}

/// The way to see and drive one technology.
#[derive(Clone, Copy, Debug)]
pub struct Strategy {
    pub perception: Perception,
    /// Shortcuts and typing are more reliable than clicking (custom-drawn or flaky trees).
    pub keyboard_first: bool,
    pub wake: Wake,
    /// One short paragraph for the model: what works best in this kind of app.
    pub advice: &'static str,
}

/// The strategy for a technology.
pub fn strategy(t: Tech) -> Strategy {
    use Perception::*;
    let s = |perception, keyboard_first, wake, advice| Strategy { perception, keyboard_first, wake, advice };
    match t {
        Tech::Win32 | Tech::Mfc => s(Tree, false, Wake::None, "Classic Win32 controls: the table is complete and exact; menus have access keys (alt+letter) and shortcuts; list views and trees are fully listed."),
        Tech::Vcl => s(Tree, true, Wake::None, "Delphi VCL app: standard controls are in the table, custom-drawn grids and toolbars are not; use menus by keyboard (alt, arrows) and the shortcuts the menu atlas shows."),
        Tech::WinForms => s(Tree, false, Wake::None, "WinForms app: controls are in the table with their names; data grids list their cells; owner-drawn controls may need see_screen."),
        Tech::Wpf => s(Tree, false, Wake::None, "WPF app: the table is rich, but long lists and grids are virtualized (only the visible rows exist): use find_item with the list's id and the item's name to bring an item that is out of view into the table."),
        Tech::Avalonia => s(Tree, false, Wake::None, "Avalonia app: controls are in the table; long lists are virtualized, scroll or use find_item."),
        Tech::Uwp | Tech::WinUi3 => s(Tree, false, Wake::None, "XAML app (UWP/WinUI): the table is rich; text fields take set_value/type_text directly; long lists are virtualized (find_item reaches items out of view)."),
        Tech::DirectUi => s(Tree, false, Wake::None, "Explorer-style DirectUI view: files are list items with names; the address bar takes a typed path (ctrl+l); long folders are virtualized (find_item with the list's id finds a file by name)."),
        Tech::Chromium => s(WebTree, false, Wake::Chromium, "Chromium browser: the page is in the table (links, buttons, fields, headings); ctrl+l then type a URL is fastest; read_text reads the whole page."),
        Tech::Gecko => s(WebTree, false, Wake::Ask, "Gecko browser (Firefox family): the page is in the table; ctrl+l then type a URL is fastest; read_text reads the whole page."),
        Tech::Electron => s(WebTree, true, Wake::Chromium, "Electron app: its whole UI is a web page, so the table shows the page structure (headings, buttons, fields) and read_text reads it; it has a command palette or shortcuts for most things (often ctrl+k or ctrl+shift+p), which beats clicking through panels."),
        Tech::Cef => s(WebTree, true, Wake::Chromium, "CEF app (embedded Chromium): the UI is a web page; the table can be thin until the page is woken, so prefer its search box and shortcuts; see_screen when the table is empty."),
        Tech::WebView2 => s(WebTree, false, Wake::Chromium, "Native app hosting Edge WebView2: the native frame and the embedded web page are both in the table; read_text reads the page part."),
        Tech::Qt => s(Tree, true, Wake::Ask, "Qt app: Foxy switches its accessibility on by asking; standard widgets appear in the table, custom-painted views (canvases, graphs, some lists) do not: use the keyboard, menus (alt), and see_screen or read_text (OCR) for what is missing."),
        Tech::Gtk => s(Tree, true, Wake::Ask, "GTK app: Windows sees little of it; use the keyboard (menus, tab, shortcuts) and see_screen/read_text (OCR)."),
        Tech::Tk => s(Pixels, true, Wake::None, "Tk app (e.g. Python IDLE): its widgets are invisible to UI Automation; use the keyboard and see_screen/read_text (OCR)."),
        Tech::Flutter => s(Tree, true, Wake::Ask, "Flutter app: its semantics tree reaches UI Automation only partly; use tab/enter and shortcuts, see_screen when the table is thin."),
        Tech::Java => s(Pixels, true, Wake::Bridge, "Java Swing/AWT app: UI Automation sees only the frame unless the Java Access Bridge is on; use the keyboard (tab, alt menus, shortcuts) and see_screen/read_text (OCR) to read it."),
        Tech::JavaFx | Tech::Swt => s(Tree, true, Wake::None, "Java UI (JavaFX/SWT): standard controls show in the table; use the keyboard where it is thin."),
        Tech::Game => s(Pixels, true, Wake::Never, "Game or 3D view: there is no UI tree, only pixels. Look with see_screen, read text with read_text (OCR), act with clicks at image points and keys; games read the raw keyboard, so use type_text with method scancodes and press_keys with hold_ms for movement."),
        Tech::Console => s(Console, true, Wake::None, "Classic console: read_text returns the console's exact text (its buffer, not OCR). Type commands with type_text and submit true; ctrl+c interrupts."),
        Tech::WindowsTerminal => s(Console, true, Wake::None, "Windows Terminal: read_text returns the exact text of the active tab. Type commands with type_text and submit true; ctrl+shift+t new tab, ctrl+tab next tab."),
        Tech::Terminal => s(Console, true, Wake::None, "Terminal emulator: type commands with type_text and submit true; read its text with read_text (its text pattern, else OCR)."),
        Tech::Remote => s(Pixels, false, Wake::Never, "Remote desktop / virtual machine window: Foxy sees only pixels here; UI Automation, set_value and invoke can't reach inside. Look with see_screen, read with read_text (OCR), click image points; keys go to the remote machine."),
        Tech::Unknown => s(Tree, false, Wake::None, "Unknown technology: trust the table when it is rich, else use see_screen and the keyboard."),
    }
}

/// What a window reveals about how it was built.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Lower-case exe name, e.g. `code.exe`.
    pub exe: String,
    pub exe_path: String,
    pub class: String,
    pub child_classes: BTreeSet<String>,
    /// Lower-case exe names of other processes owning child windows (msedgewebview2.exe…).
    pub child_processes: BTreeSet<String>,
    /// Classes of the process's other top-level windows (including hidden ones).
    pub sibling_classes: BTreeSet<String>,
    pub framework_ids: BTreeSet<String>,
    /// Lower-case module names loaded by the process (empty when it can't be read, e.g. elevated).
    pub modules: BTreeSet<String>,
    /// Marker files found next to the exe (lower-case relative paths).
    pub files: BTreeSet<String>,
}

/// The technology of one app, with the reasons.
#[derive(Clone, Debug)]
pub struct AppTech {
    pub tech: Tech,
    /// More precise flavour when known: "Qt 6", "Unity", "Unreal", ".NET MAUI"…
    pub detail: String,
    pub evidence: Vec<String>,
    pub framework_ids: Vec<String>,
    /// Java only: whether the Java Access Bridge is loaded in the app.
    pub access_bridge: Option<bool>,
    /// Milliseconds the detection took (0 when cached).
    pub millis: u64,
}

impl AppTech {
    pub fn strategy(&self) -> Strategy {
        strategy(self.tech)
    }

    /// "Electron (VS Code-like web UI)": the name with its detail.
    pub fn label(&self) -> String {
        if self.detail.is_empty() { self.tech.name().into() } else { format!("{} ({})", self.tech.name(), self.detail) }
    }
}

/// Executables of Chromium browsers.
pub const CHROMIUM_BROWSERS: &[&str] = &[
    "chrome.exe", "msedge.exe", "brave.exe", "opera.exe", "opera_gx.exe", "vivaldi.exe", "arc.exe", "chromium.exe",
    "thorium.exe", "yandex.exe", "browser.exe", "comet.exe", "dia.exe", "supermium.exe",
];
/// Remote desktop and virtual machine viewers.
const REMOTE_EXES: &[&str] = &[
    "mstsc.exe", "msrdc.exe", "vmconnect.exe", "vmware.exe", "vmplayer.exe", "vmware-vmx.exe", "virtualboxvm.exe",
    "vboxsdl.exe", "wfica32.exe", "cdviewer.exe", "vncviewer.exe", "tvnviewer.exe", "parsecd.exe", "moonlight.exe",
    "windowsapp.exe", "remotedesktop.exe",
];
/// Window classes of remote sessions and VM consoles.
const REMOTE_CLASSES: &[&str] = &["TscShellContainerClass", "VMPlayerFrame", "VMUIFrame", "Transparent Windows Client", "vncviewer"];
/// Window classes of game engines and graphics frameworks.
const GAME_CLASSES: &[&str] = &[
    "UnityWndClass", "UnrealWindow", "SDL_app", "GLFW30", "Valve001", "SFML_Window", "LWJGL", "GxWindowClass",
    "GxWindowClassD3d", "CryENGINE", "Godot_Window", "Engine", "Bevy",
];
/// Modules that mark a game engine.
const GAME_MODULES: &[&str] = &["unityplayer.dll", "gameassembly.dll", "mono-2.0-bdwgc.dll", "fmod.dll", "steam_api64.dll", "eossdk-win64-shipping.dll"];
/// Marker files checked next to the exe.
const MARKER_FILES: &[&str] = &[
    "resources\\app.asar", "resources\\app", "libcef.dll", "flutter_windows.dll", "unityplayer.dll", "gameassembly.dll",
    "qt5core.dll", "qt6core.dll", "qt5widgets.dll", "qt6widgets.dll", "webview2loader.dll", "avalonia.dll",
    "avalonia.base.dll", "microsoft.maui.dll", "microsoft.ui.xaml.dll", "libgtk-3-0.dll", "libgtk-win32-2.0-0.dll",
    "tk86t.dll", "jvm.dll", "jre", "electron.exe", "snapshot_blob.bin", "chrome_elf.dll", "d3d12.dll", "vulkan-1.dll",
];

fn has(set: &BTreeSet<String>, needle: &str) -> bool {
    set.iter().any(|s| s.eq_ignore_ascii_case(needle))
}

fn any_prefix(set: &BTreeSet<String>, prefix: &str) -> bool {
    set.iter().any(|s| s.starts_with(prefix))
}

/// Qt's version from its module or window class names ("Qt6", "Qt5"): "Qt 6".
fn qt_version(f: &Facts) -> String {
    let all = f.modules.iter().chain(&f.files).chain(std::iter::once(&f.class));
    for s in all {
        let l = s.to_lowercase();
        for v in ['6', '5', '4'] {
            if l.starts_with(&format!("qt{v}")) {
                return format!("Qt {v}");
            }
        }
    }
    String::new()
}

/// A Delphi VCL class: "TMainForm", "TfrmMain" ("T" then a capital or a lower-case "frm"/"form").
fn vcl_class(class: &str) -> bool {
    let mut c = class.chars();
    c.next() == Some('T') && class.len() > 3 && class.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') && {
        let rest = &class[1..];
        rest.chars().next().is_some_and(|ch| ch.is_ascii_uppercase()) || rest.starts_with("frm") || rest.starts_with("form")
    }
}

/// The technology the facts point to, most specific first, with the evidence.
pub fn classify(f: &Facts) -> AppTech {
    let exe = f.exe.to_lowercase();
    let class = f.class.as_str();
    let mut ev: Vec<String> = Vec::new();
    let mut detail = String::new();
    let fid = |id: &str| f.framework_ids.iter().any(|x| x.eq_ignore_ascii_case(id));
    let tech = if REMOTE_EXES.contains(&exe.as_str()) || REMOTE_CLASSES.contains(&class) {
        ev.push(format!("remote viewer: {} / class {class}", f.exe));
        Tech::Remote
    } else if class == "ConsoleWindowClass" || class == "PseudoConsoleWindow" {
        ev.push(format!("class {class}"));
        Tech::Console
    } else if class == "CASCADIA_HOSTING_WINDOW_CLASS" || exe == "windowsterminal.exe" {
        ev.push(format!("class {class}"));
        Tech::WindowsTerminal
    } else if ["mintty", "Alacritty", "org.wezfurlong.wezterm", "VirtualConsoleClass", "PuTTY", "KiTTY"].contains(&class)
        || ["mintty.exe", "alacritty.exe", "wezterm-gui.exe", "conemu64.exe", "putty.exe", "tabby.exe", "hyper.exe"].contains(&exe.as_str())
    {
        ev.push(format!("terminal {} / class {class}", f.exe));
        Tech::Terminal
    } else if GAME_CLASSES.contains(&class) || GAME_MODULES.iter().any(|m| has(&f.modules, m) || has(&f.files, m)) || exe.ends_with("-win64-shipping.exe") {
        let engine = if class == "UnityWndClass" || has(&f.modules, "unityplayer.dll") || has(&f.files, "unityplayer.dll") {
            "Unity"
        } else if class == "UnrealWindow" || exe.ends_with("-win64-shipping.exe") {
            "Unreal"
        } else if class.starts_with("Gx") {
            "Blizzard engine"
        } else if class == "SDL_app" {
            "SDL"
        } else if class == "GLFW30" {
            "GLFW"
        } else {
            ""
        };
        detail = engine.into();
        ev.push(format!("game: class {class}{}", if engine.is_empty() { String::new() } else { format!(", {engine}") }));
        Tech::Game
    } else if class == "MozillaWindowClass" || class == "MozillaDialogClass" {
        ev.push(format!("class {class}"));
        Tech::Gecko
    } else if f.child_processes.iter().any(|p| p == "msedgewebview2.exe") || has(&f.child_classes, "EmbeddedBrowserWebView") || has(&f.modules, "embeddedbrowserwebview.dll") {
        ev.push("child window of msedgewebview2.exe / EmbeddedBrowserWebView".into());
        Tech::WebView2
    } else if CHROMIUM_BROWSERS.contains(&exe.as_str()) && class.starts_with("Chrome_WidgetWin") {
        ev.push(format!("{} with class {class}", f.exe));
        Tech::Chromium
    } else if class.starts_with("Chrome_WidgetWin") && (has(&f.files, "resources\\app.asar") || has(&f.files, "resources\\app") || has(&f.files, "electron.exe")) {
        ev.push(format!("class {class} + resources\\app.asar next to the exe"));
        Tech::Electron
    } else if has(&f.modules, "libcef.dll") || has(&f.files, "libcef.dll") {
        ev.push("libcef.dll".into());
        Tech::Cef
    } else if class.starts_with("Chrome_WidgetWin") {
        // A Chromium shell without app.asar: Electron with a packed app, NW.js, or a Chromium fork.
        ev.push(format!("class {class} (Chromium shell)"));
        if has(&f.files, "snapshot_blob.bin") || has(&f.files, "chrome_elf.dll") || fid("Chrome") { Tech::Electron } else { Tech::Chromium }
    } else if (class.starts_with("Qt") && class.contains("QWindow")) || class == "QWidget" || any_prefix(&f.modules, "qt5core") || any_prefix(&f.modules, "qt6core") || has(&f.files, "qt5core.dll") || has(&f.files, "qt6core.dll") {
        detail = qt_version(f);
        ev.push(format!("class {class}{}", if detail.is_empty() { String::new() } else { format!(", {detail}") }));
        Tech::Qt
    } else if class == "FLUTTER_RUNNER_WIN32_WINDOW" || has(&f.child_classes, "FLUTTERVIEW") || has(&f.files, "flutter_windows.dll") || has(&f.modules, "flutter_windows.dll") {
        ev.push(format!("class {class} / flutter_windows.dll"));
        Tech::Flutter
    } else if class.starts_with("SunAwt") {
        let bridge = f.modules.iter().any(|m| m.contains("accessbridge"));
        ev.push(format!("class {class}{}", if bridge { ", Java Access Bridge loaded" } else { ", no Java Access Bridge" }));
        return AppTech { tech: Tech::Java, detail, evidence: ev, framework_ids: f.framework_ids.iter().cloned().collect(), access_bridge: Some(bridge), millis: 0 };
    } else if class.starts_with("GlassWndClass") {
        ev.push(format!("class {class}"));
        Tech::JavaFx
    } else if class.starts_with("SWT_Window") {
        ev.push(format!("class {class}"));
        Tech::Swt
    } else if class.starts_with("gdkWindow") || has(&f.files, "libgtk-3-0.dll") {
        ev.push(format!("class {class}"));
        Tech::Gtk
    } else if class == "TkTopLevel" || class == "TkChild" {
        ev.push(format!("class {class}"));
        Tech::Tk
    } else if class.starts_with("HwndWrapper[") || fid("WPF") {
        ev.push(format!("class {} / FrameworkId WPF", clip_class(class)));
        Tech::Wpf
    } else if class.starts_with("WindowsForms") || fid("WinForm") {
        ev.push(format!("class {} / FrameworkId WinForm", clip_class(class)));
        Tech::WinForms
    } else if class.starts_with("Avalonia") || has(&f.files, "avalonia.dll") || has(&f.files, "avalonia.base.dll") {
        ev.push(format!("class {class}"));
        Tech::Avalonia
    } else if matches!(class, "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW") {
        // Explorer: its file views are DirectUI even though its command bar loads WinUI.
        ev.push(format!("class {class} (Explorer)"));
        Tech::DirectUi
    } else if class == "WinUIDesktopWin32WindowClass" || has(&f.files, "microsoft.ui.xaml.dll") || has(&f.modules, "microsoft.ui.xaml.dll") {
        if has(&f.files, "microsoft.maui.dll") {
            detail = ".NET MAUI".into();
        }
        ev.push(format!("class {class} / Microsoft.UI.Xaml"));
        Tech::WinUi3
    } else if class == "ApplicationFrameWindow" || class == "Windows.UI.Core.CoreWindow" || fid("XAML") {
        ev.push(format!("class {class} / FrameworkId XAML"));
        Tech::Uwp
    } else if fid("DirectUI") || has(&f.child_classes, "DirectUIHWND") {
        ev.push("DirectUIHWND / FrameworkId DirectUI".into());
        Tech::DirectUi
    } else if vcl_class(class) && (has(&f.sibling_classes, "TApplication") || class.to_lowercase().contains("form") || f.modules.iter().any(|m| m.starts_with("vcl") || m.starts_with("rtl"))) {
        ev.push(format!("class {class} (Delphi form)"));
        Tech::Vcl
    } else if class.starts_with("Afx:") || f.modules.iter().any(|m| m.starts_with("mfc")) {
        ev.push(format!("class {} / MFC", clip_class(class)));
        Tech::Mfc
    } else if fid("Win32") || class == "#32770" || !class.is_empty() {
        ev.push(format!("class {} / FrameworkId Win32", clip_class(class)));
        Tech::Win32
    } else {
        Tech::Unknown
    };
    // Engines inside an otherwise ordinary frame.
    if tech == Tech::Win32 && (has(&f.modules, "d3d12.dll") || has(&f.modules, "vulkan-1.dll")) && f.child_classes.is_empty() && f.framework_ids.len() <= 1 {
        ev.push("Direct3D 12 / Vulkan with no child controls".into());
        return AppTech { tech: Tech::Game, detail, evidence: ev, framework_ids: f.framework_ids.iter().cloned().collect(), access_bridge: None, millis: 0 };
    }
    AppTech { tech, detail, evidence: ev, framework_ids: f.framework_ids.iter().cloned().collect(), access_bridge: None, millis: 0 }
}

fn clip_class(c: &str) -> String {
    foxy_core::clip(c, 40)
}

// ---------------------------------------------------------------- gathering facts

/// Classes and owning processes of a window's descendants (at most `cap`).
fn children(top: HWND, cap: usize) -> Vec<(String, u32)> {
    struct Acc {
        out: Vec<(String, u32)>,
        cap: usize,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: l is the &mut Acc passed below, alive for the whole enumeration.
        let acc = unsafe { &mut *(l.0 as *mut Acc) };
        acc.out.push((class_name(h), pid_of(h)));
        BOOL((acc.out.len() < acc.cap) as i32)
    }
    let mut acc = Acc { out: Vec::new(), cap };
    // SAFETY: the callback only touches `acc`, which outlives the call.
    unsafe {
        let _ = EnumChildWindows(Some(top), Some(each), LPARAM(&mut acc as *mut Acc as isize));
    }
    acc.out
}

/// Classes of the other top-level windows of process `pid` (hidden ones too).
fn sibling_classes(pid: u32, skip: HWND) -> BTreeSet<String> {
    struct Acc {
        pid: u32,
        skip: isize,
        out: BTreeSet<String>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: l is the &mut Acc passed below, alive for the whole enumeration.
        let acc = unsafe { &mut *(l.0 as *mut Acc) };
        let mut pid = 0;
        // SAFETY: pid is a valid out pointer.
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == acc.pid && h.0 as isize != acc.skip && acc.out.len() < 64 {
            acc.out.insert(class_name(h));
        }
        BOOL(1)
    }
    let mut acc = Acc { pid, skip: skip.0 as isize, out: BTreeSet::new() };
    // SAFETY: the callback only touches `acc`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut acc as *mut Acc as isize));
    }
    acc.out
}

/// Lower-case names of the modules process `pid` loaded (empty when it can't be read).
pub(crate) fn modules(pid: u32) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    // SAFETY: the snapshot handle is closed before returning; the entry struct is sized for the API.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) else { return out };
        let mut e = MODULEENTRY32W { dwSize: size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
        if Module32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szModule.iter().position(|&c| c == 0).unwrap_or(e.szModule.len());
                out.insert(String::from_utf16_lossy(&e.szModule[..n]).to_lowercase());
                if out.len() > 3000 || Module32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Marker files next to `exe` (and in its parent folder, where Electron/Squirrel apps keep `app-x.y`).
fn marker_files(exe: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(dir) = Path::new(exe).parent() else { return out };
    for m in MARKER_FILES {
        if dir.join(m).exists() {
            out.insert((*m).to_string());
        }
    }
    out
}

/// Cache key of an exe version: path, size, date.
fn stamp(exe: &str) -> String {
    let m = std::fs::metadata(exe).ok();
    let t = m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    format!("{exe}|{}|{t}", m.map_or(0, |m| m.len()))
}

static CACHE: Mutex<Option<HashMap<String, AppTech>>> = Mutex::new(None);

impl Eyes {
    /// The UI technology of a top-level window, cached per exe version and window class.
    pub fn app_tech(&self, window: isize) -> AppTech {
        let h = hwnd(window);
        let class = class_name(h);
        let exe_path = process_path(window);
        let key = format!("{}|{class}", stamp(&exe_path));
        if let Some(hit) = CACHE.lock().ok().and_then(|c| c.as_ref().and_then(|c| c.get(&key).cloned())) {
            return AppTech { millis: 0, ..hit };
        }
        let t = Instant::now();
        let facts = self.facts(window);
        let mut found = classify(&facts);
        found.millis = t.elapsed().as_millis() as u64;
        // A window whose tree can't be read yet (hung, starting) may be mis-read: only confident answers are kept.
        if found.tech != Tech::Unknown
            && let Ok(mut c) = CACHE.lock()
        {
            let c = c.get_or_insert_with(HashMap::new);
            if c.len() > 256 {
                c.clear();
            }
            c.insert(key, found.clone());
        }
        found
    }

    /// Everything [`classify`] looks at, for one top-level window.
    pub fn facts(&self, window: isize) -> Facts {
        let h = hwnd(window);
        let pid = pid_of(h);
        let exe_path = process_path(window);
        let mut f = Facts { exe: process_name(pid).to_lowercase(), class: class_name(h), files: marker_files(&exe_path), exe_path, ..Default::default() };
        for (class, child_pid) in children(h, 400) {
            if child_pid != pid && child_pid != 0 {
                f.child_processes.insert(process_name(child_pid).to_lowercase());
            }
            f.child_classes.insert(class);
        }
        f.sibling_classes = sibling_classes(pid, h);
        f.modules = modules(pid);
        f.framework_ids = self.framework_ids(h);
        f
    }

    /// The UIA FrameworkIds of a window and its direct children, in one call.
    fn framework_ids(&self, h: HWND) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let a = self.automation();
        // SAFETY: plain COM calls on live interfaces; VARIANTs are owned and dropped.
        unsafe {
            let Ok(req) = a.CreateCacheRequest() else { return out };
            let _ = req.AddProperty(UIA_FrameworkIdPropertyId);
            let _ = req.SetTreeScope(windows::Win32::UI::Accessibility::TreeScope(TreeScope_Element.0 | TreeScope_Children.0));
            let Ok(root) = a.ElementFromHandleBuildCache(h, &req) else { return out };
            let mut add = |el: &windows::Win32::UI::Accessibility::IUIAutomationElement| {
                if let Ok(id) = el.CachedFrameworkId() {
                    let s = String::from_utf16_lossy(&id);
                    if !s.is_empty() {
                        out.insert(s);
                    }
                }
            };
            add(&root);
            if let Ok(kids) = root.GetCachedChildren() {
                for i in 0..kids.Length().unwrap_or(0).min(64) {
                    if let Ok(k) = kids.GetElement(i) {
                        add(&k);
                    }
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------- accessibility wake-up

/// Window classes of toolkits that switch accessibility on when a client asks their window (`WM_GETOBJECT`).
fn asks_to_wake(class: &str) -> bool {
    (class.starts_with("Qt") && class.contains("QWindow"))
        || class == "MozillaWindowClass"
        || class.starts_with("gdkWindow")
        || class == "FLUTTER_RUNNER_WIN32_WINDOW"
        || class.starts_with("GlassWndClass")
        || class.starts_with("SWT_Window")
}

/// `OBJID_CLIENT`: the MSAA client object; asking for it turns accessibility on in Qt 5, Gecko and GTK.
const OBJID_CLIENT: isize = -4;
/// UIA's root object id.
const UIA_ROOT: isize = -25;
/// Ask again after this long (a toolkit may switch it off when nobody seems to listen).
const REWAKE: Duration = Duration::from_secs(10);

static WOKEN: Mutex<Option<HashMap<isize, Instant>>> = Mutex::new(None);

/// Switches on the accessibility of toolkits that build it on demand (Qt, Gecko, GTK, Flutter, JavaFX, SWT), with
/// no restart and no environment variable: their top window is asked for its MSAA and UIA roots. True when a window was asked for the first time (its tree may need a moment to fill).
pub(crate) fn wake_accessibility(top: HWND) -> bool {
    let class = class_name(top);
    if !asks_to_wake(&class) {
        return false;
    }
    let key = top.0 as isize;
    let first;
    {
        let Ok(mut map) = WOKEN.lock() else { return false };
        let map = map.get_or_insert_with(HashMap::new);
        match map.get(&key) {
            Some(t) if t.elapsed() < REWAKE => return false,
            prev => first = prev.is_none(),
        }
        if map.len() > 512 {
            map.clear();
        }
        map.insert(key, Instant::now());
    }
    for obj in [OBJID_CLIENT, UIA_ROOT] {
        let mut result = 0usize;
        // SAFETY: WM_GETOBJECT with plain integer arguments; the timeout bounds the wait.
        unsafe {
            SendMessageTimeoutW(top, WM_GETOBJECT, WPARAM(0), LPARAM(obj), SMTO_ABORTIFHUNG, 150, Some(&mut result));
        }
    }
    if first {
        // The toolkit builds its tree right after the first request: give it a moment before reading.
        std::thread::sleep(Duration::from_millis(60));
    }
    first
}

// ---------------------------------------------------------------- tree quality

/// How much the UI Automation table of a window says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// Many named, actionable elements: work from the table.
    Rich,
    /// Enough to work with.
    Usable,
    /// A few elements: add pixels.
    Thin,
    /// Nothing inside the frame: pixels only.
    Empty,
}

/// Measures a scene's table: (quality, named elements, actionable elements).
pub fn tree_quality(scene: &Scene) -> (Quality, usize, usize) {
    const ACTIONABLE: &[&str] = &["button", "link", "edit", "checkbox", "radio", "combobox", "menuitem", "listitem", "tabitem", "treeitem", "slider", "dataitem", "hyperlink", "splitbutton"];
    let real = scene.elements.iter().filter(|e| e.id > 0 && e.role != "note");
    let named = real.clone().filter(|e| !e.name.trim().is_empty()).count();
    let actionable = real.filter(|e| ACTIONABLE.contains(&e.role.as_str())).count();
    let q = match (named, actionable) {
        (n, a) if n >= 25 && a >= 8 => Quality::Rich,
        (n, a) if n >= 8 && a >= 3 => Quality::Usable,
        (0, 0) => Quality::Empty,
        _ => Quality::Thin,
    };
    (q, named, actionable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(exe: &str, class: &str) -> Facts {
        Facts { exe: exe.into(), class: class.into(), ..Default::default() }
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn classifies_the_common_toolkits() {
        let cases: Vec<(Facts, Tech)> = vec![
            (facts("notepad.exe", "Notepad"), Tech::Win32),
            (Facts { files: set(&["resources\\app.asar"]), ..facts("code.exe", "Chrome_WidgetWin_1") }, Tech::Electron),
            (facts("chrome.exe", "Chrome_WidgetWin_1"), Tech::Chromium),
            (facts("zen.exe", "MozillaWindowClass"), Tech::Gecko),
            (Facts { modules: set(&["libcef.dll"]), ..facts("spotify.exe", "Chrome_WidgetWin_0") }, Tech::Cef),
            (Facts { child_processes: set(&["msedgewebview2.exe"]), ..facts("olk.exe", "Olk Host") }, Tech::WebView2),
            (facts("qbittorrent.exe", "Qt5152QWindowIcon"), Tech::Qt),
            (facts("rustdesk.exe", "FLUTTER_RUNNER_WIN32_WINDOW"), Tech::Flutter),
            (facts("powershell_ise.exe", "HwndWrapper[PowerShell_ISE.exe;;abc]"), Tech::Wpf),
            (facts("app.exe", "WindowsForms10.Window.8.app.0.141b42a_r6_ad1"), Tech::WinForms),
            (facts("applicationframehost.exe", "ApplicationFrameWindow"), Tech::Uwp),
            (facts("taskmgr.exe", "WinUIDesktopWin32WindowClass"), Tech::WinUi3),
            (facts("java.exe", "SunAwtFrame"), Tech::Java),
            (facts("pythonw.exe", "TkTopLevel"), Tech::Tk),
            (facts("cmd.exe", "ConsoleWindowClass"), Tech::Console),
            (facts("windowsterminal.exe", "CASCADIA_HOSTING_WINDOW_CLASS"), Tech::WindowsTerminal),
            (facts("mintty.exe", "mintty"), Tech::Terminal),
            (facts("mstsc.exe", "TscShellContainerClass"), Tech::Remote),
            (facts("wow.exe", "GxWindowClass"), Tech::Game),
            (facts("game.exe", "UnityWndClass"), Tech::Game),
            (Facts { sibling_classes: set(&["TApplication"]), ..facts("compil32.exe", "TCompileForm") }, Tech::Vcl),
            (facts("winrar.exe", "Afx:00400000:8"), Tech::Mfc),
            (Facts { framework_ids: set(&["DirectUI", "Win32"]), ..facts("explorer.exe", "CabinetWClass") }, Tech::DirectUi),
            (Facts { modules: set(&["microsoft.ui.xaml.dll"]), ..facts("explorer.exe", "CabinetWClass") }, Tech::DirectUi),
            (facts("x.exe", ""), Tech::Unknown),
        ];
        for (f, want) in cases {
            let got = classify(&f);
            assert_eq!(got.tech, want, "{} / {}: {:?}", f.exe, f.class, got.evidence);
            assert!(want == Tech::Unknown || !got.evidence.is_empty());
        }
    }

    #[test]
    fn java_reports_its_access_bridge() {
        let off = classify(&facts("javaw.exe", "SunAwtFrame"));
        assert_eq!(off.access_bridge, Some(false));
        assert_eq!(off.strategy().wake, Wake::Bridge);
        let on = classify(&Facts { modules: set(&["javaaccessbridge.dll"]), ..facts("javaw.exe", "SunAwtFrame") });
        assert_eq!(on.access_bridge, Some(true));
    }

    #[test]
    fn qt_version_and_game_engine_are_named() {
        assert_eq!(classify(&Facts { modules: set(&["qt6core.dll"]), ..facts("ida.exe", "Qt6QWindowIcon") }).detail, "Qt 6");
        assert_eq!(classify(&facts("g.exe", "UnityWndClass")).detail, "Unity");
        assert_eq!(classify(&facts("shooter-win64-shipping.exe", "x")).detail, "Unreal");
    }

    #[test]
    fn strategies_match_the_technology() {
        assert_eq!(strategy(Tech::Remote).perception, Perception::Pixels);
        assert_eq!(strategy(Tech::Game).perception, Perception::Pixels);
        assert_eq!(strategy(Tech::Console).perception, Perception::Console);
        assert_eq!(strategy(Tech::Electron).perception, Perception::WebTree);
        assert_eq!(strategy(Tech::Qt).wake, Wake::Ask);
        assert!(strategy(Tech::Wpf).advice.contains("find_item"));
        assert!(Tech::Remote.pixels_only() && Tech::WindowsTerminal.is_terminal() && Tech::WebView2.is_web());
    }

    #[test]
    fn vcl_classes_look_like_delphi_forms() {
        assert!(vcl_class("TMainForm") && vcl_class("TfrmMain"));
        assert!(!vcl_class("Notepad") && !vcl_class("TkTopLevel") && !vcl_class("T"));
    }

    #[test]
    fn quality_counts_named_and_actionable_elements() {
        let mut s = Scene::default();
        assert_eq!(tree_quality(&s).0, Quality::Empty);
        for i in 1..=30u32 {
            s.elements.push(foxy_core::Element { id: i, role: "button".into(), name: format!("b{i}"), ..Default::default() });
        }
        assert_eq!(tree_quality(&s), (Quality::Rich, 30, 30));
        s.elements.truncate(4);
        assert_eq!(tree_quality(&s).0, Quality::Thin);
    }

    #[test]
    fn detects_a_window_of_this_pc() {
        let eyes = Eyes::new().unwrap();
        let Some(w) = crate::list_windows().into_iter().next() else { return };
        let t = eyes.app_tech(w.hwnd);
        println!("{} \"{}\": {} {:?} in {} ms", w.process, w.title, t.label(), t.evidence, t.millis);
        let again = eyes.app_tech(w.hwnd);
        assert_eq!(again.tech, t.tech);
    }
}
