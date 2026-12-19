<p align="center">
  <img src="brand/foxy/readme-banner.png" alt="Foxy — uses your Windows PC like a person, with any AI model" width="100%">
</p>

<p align="center">
  <b>One small native exe.</b> Foxy sees your screen, works with his own pointer next to yours, types, and asks before anything risky.<br>
  Tap <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> to type to him, double-tap for the full chat, hold it to talk. Works with Claude or any OpenAI-compatible model, or as an MCP server for Claude Code, Codex and Cursor.
</p>

---

## Why Foxy

Most desktop agents are Python or Electron stacks that re-read the whole screen and call the model once per
click. Foxy is built the other way round:

- **Native and tiny.** One 12.5 MB Rust exe, no runtime, nothing in the background when idle. Use the
  per-user installer (no admin) or just run the portable exe.
- **Talk to it, offline and free.** Hold the hotkey, press <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Space</kbd> or click
  the mic, and speak in English or French (German and Spanish too).
  Speech becomes text on your PC with no key and no internet; nothing you say leaves the machine.
- **Reads the UI, not just pixels.** Windows UI Automation gives the model a compact table of real buttons,
  fields and links, with stable ids. Pixels and OCR are the fallback for canvases and games.
- **Several actions per model call.** Click a field, type, press Enter, then check the screen once.
- **Two cursors: you both work at once.** Foxy has his own orange pointer and works in his own window, even behind
  yours: buttons are pressed through UI Automation, text goes straight into fields, plain keys are posted to the
  window. Your pointer, keyboard and window in front stay yours. When an app really needs the real mouse or a
  shortcut, Foxy waits until your hands are still, borrows them for about a tenth of a second (your keys are held
  back meanwhile), then puts your pointer and window back.
- **You always win.** Move your mouse, scroll and type freely while he works. A real click of yours (anywhere but
  Foxy's own windows), <kbd>Esc</kbd> in the app he works in (or a double <kbd>Esc</kbd> anywhere) or Stop ends the task; talking or typing to Foxy pauses and steers it. Risky
  steps (send, pay, delete, install, passwords, terminals) need your OK, decided in code, not by the model.
- **You can see what it does.** Foxy's pointer fades in only when he really uses the mouse (a click, drag, stroke,
  hover or wheel at a point), glides to the target with a ripple on every click and a name tag saying what he is
  doing, then fades out; typing, keys and UI Automation never bring it out. Foxy himself peeks in from the nearest screen edge (small,
  medium or large) and answers in his speech bubble. He is hidden from screenshots, so the model never sees him.
- **Paints and drags like a person.** Ask for a picture and the model writes one short scene
  (`sky day; ground grass; house; tree; sun; 2 clouds`): Foxy lays it out from a built-in library of 513 flat
  pictures (Fluent Emoji Flat, names in English, French, German, Spanish and Arabic; `draw find` looks one up),
  then paints it in Paint with the real tools: exact colours through Paint's colour dialog, outlines with the
  pencil, then the bucket, back to front. He compares the canvas with the target, corrects what's off (at most
  2 passes, no model call) and reports the similarity. "Make it more colourful" or "add a dog" edits the
  remembered scene (`edit; vivid`, `edit; dog`) and repaints only what changed. A short SVG covers what the
  library lacks. Foxy Ink still turns a small vector program (SVG paths, lines, rects, circles, arcs, fills,
  per-stroke pen) into strokes in whiteboards or web canvases, drawn with Foxy's own synthetic pen so your mouse
  stays yours (the borrowed mouse is the fallback, and for Paint's pixel-exact outlines). A finished SVG can be
  pasted as a picture instead. Real drags (sliders, files, chess pieces, selections) move smoothly with every
  intermediate move, by pen first, and a drag stopped midway puts the item back.
  "How do I…" questions get Guide marks (point, circle, arrow, highlight) on his overlay, without clicking.
- **Knows common apps.** Built-in tips for 32 apps and 27 web sites (browsers, Explorer, Office, Settings, Teams,
  Spotify, VS Code, Photoshop, Gmail, YouTube…), sent once per app per task, plus a screenshot fallback when an app exposes no UI tree.
- **Any model, set up in a click.** Pick a provider from a list: Anthropic Claude (native Messages API), OpenAI,
  Google Gemini, OpenRouter (sign in with your browser, no key to copy), Groq, Mistral, DeepSeek, xAI, Hugging Face,
  Together, Fireworks, Cerebras, Ollama or LM Studio on this PC, or any OpenAI-compatible URL. Settings lists the
  endpoint's models for you and suggests the best one.

## Quick start

**One line** in PowerShell (Windows 10 1809+ or 11, 64-bit). It downloads the latest release, checks its SHA-256
against the release's `SHA256SUMS.txt`, installs for you only (no admin) and starts Foxy:

```powershell
irm https://github.com/Kirazul/Foxy/releases/latest/download/install.ps1 | iex
```

From cmd or any other shell: `powershell -ExecutionPolicy Bypass -c "irm https://github.com/Kirazul/Foxy/releases/latest/download/install.ps1 | iex"`.
Set `$env:FOXY_PORTABLE='1'` first for the portable exe only, `$env:FOXY_UNINSTALL='1'` to remove Foxy (your
settings and keys stay). The same line updates an installed Foxy. Read the script first if you like:
[`scripts/install.ps1`](scripts/install.ps1).

1. Or download `Foxy-<version>-setup.exe` (installs for you only, no admin) or the portable `Foxy-<version>-portable.exe` from the [releases page](https://github.com/Kirazul/Foxy/releases/latest).
2. The first time, Foxy asks your name and how he should think: pick a provider and either sign in with your
   browser (OpenRouter), press **Get a key** (the provider's key page opens; copy the key there and Foxy fills it
   in by himself), use Ollama / LM Studio on this PC, or enter any OpenAI-compatible URL. You can skip this and do
   it later in Settings.
3. Press <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> (if another app already uses it, Foxy takes
   <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F</kbd>; you can pick your own in Settings), type
   *"open Notepad and write a haiku about foxes"*, press <kbd>Enter</kbd>.

`foxy.exe doctor` checks the key, the endpoint, UI Automation, screenshots, OCR and the microphone.

### Build it yourself

Needs Rust and the Visual Studio C++ build tools. [Inno Setup](https://jrsoftware.org/isinfo.php) 6.6+ only for the setup exe.

```powershell
cargo build --release
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

The script builds, runs the tests, and writes the portable exe, the setup exe and `SHA256SUMS.txt` to `dist\`.

### Everyday use

| You do | Foxy does |
|---|---|
| Tap the hotkey | Opens the quick bar where you are. <kbd>Enter</kbd> sends and hides it; Foxy answers in his bubble |
| Double-tap the hotkey | Opens the full chat: history, settings, suggestions. Drag it anywhere; it remembers where |
| Hold the hotkey and speak | Records while held, transcribes on your PC, runs it |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Space</kbd> (voice shortcut) | Hold to talk and let go to send; or tap it and just speak: a pause (or a second tap) sends |
| The mic button next to Send | Click and speak; click again (or pause) to send. <kbd>Esc</kbd> cancels |
| Say "Foxy" | He peeks in from the screen edge and listens ("Listening…" in his bubble); stop talking and it is sent, and he answers in his bubble. "Foxy, open Spotify" works in one breath. Voice never opens the chat: with the chat already open, the take shows there |
| Talk while he works | The task pauses and your words reach it; "continue" / "vas-y" goes on, "stop" / "arrête" cancels. Typing in the chat works the same way |
| <kbd>↑</kbd> / <kbd>↓</kbd> in the input | Earlier requests. `/clear` empties the log, `/settings` opens Settings |
| Move the mouse, scroll, type or click in your other apps while Foxy works | Nothing stops: you each have your own pointer |
| Click in the app Foxy is working in | You took over: he pauses at once. Say "continue" or press Give back |
| <kbd>Esc</kbd> in that app (or twice within a second anywhere) | Stops the task |
| A risky step comes up | Foxy asks with an Allow / Deny card (<kbd>Enter</kbd> / <kbd>Esc</kbd>) |
| Right-click the tray fox | Open, Settings, Stop, Quit |

### From the command line

```powershell
.\target\release\foxy.exe do "open Settings and turn on dark mode"
```

Prints every step. Risky steps are refused in this mode, because nobody is there to approve them, unless
`FOXY_FULL_ACCESS=1` is set.

### As an MCP server (Claude Code, Codex, Cursor…)

```powershell
claude mcp add foxy -- C:\path\to\foxy.exe mcp
```

Tools: `scene`, `list_windows`, `app_state`, `screenshot` (with numbered element boxes or a zoom on one element),
`click`, `type_text`, `paste_text`, `press_keys`, `scroll`, `drag`, `set_value`, `perform_action` (invoke, toggle,
expand… without the mouse), `launch_app`, `focus_window`, `read_text`, `wait`. Every acting tool goes through the
same guard; approvals pop up on your screen. Each action returns a `verification:` line (verified only when the
new state was read back) and the settled new screen, so the client needs no extra call.

### Settings

Open Settings from the gear in the chat, the tray menu or `/settings`. Changes apply to the next request, no
restart.

- **Model:** the provider list (badge, name, how you connect; "In use", "Key saved" and "Running" marks), then
  for the chosen one: browser sign-in, or the key (Get a key opens the provider's page, and for up to 3 minutes
  Foxy watches the clipboard for text shaped like that provider's keys only; the key is masked and never shown
  again), the local server's state, or URL + key + API style for a custom endpoint. Then the model, from the
  endpoint's own list with friendly names and a recommended default, a status line
  (`✓ Connected · 13 models · 480 ms` or what to fix), thinking effort, and Test connection. Each provider keeps
  its own key, so switching back and forth needs no new key.
- **Voice:** whether the offline speech engine is installed, your voice shortcut, and the "Foxy" wake word.
- **General:** language (Automatic follows Windows; previewed live, Cancel goes back), fox size, dark / light /
  system theme, your hotkey, full access.

Settings are saved as user environment variables, so scripts and `foxy do` see the same values. Keys are the
exception: Settings keeps them in Windows Credential Manager (`Foxy/<provider>`, `Foxy/active`); a key set as an
environment variable still works and wins. Keys an older version saved in plain text move there on the next start
(the plain copy is removed only after the stored one reads back the same).

| Variable | Default | What |
|---|---|---|
| `FOXY_API_KEY` (or `GROQ_API_KEY`) | — | The active model key (Settings stores it in Credential Manager instead) |
| `FOXY_KEY_<PROVIDER>` | — | Each provider's own key (`FOXY_KEY_ANTHROPIC`, `FOXY_KEY_OPENROUTER`…); Settings stores them in Credential Manager so switching providers keeps keys |
| `FOXY_BASE_URL` | `https://api.groq.com/openai/v1` | `https://api.anthropic.com/v1` for Claude, or any OpenAI-compatible endpoint |
| `FOXY_API_STYLE` | from the endpoint | `responses` (OpenAI's Responses API; the default on `api.openai.com`), `chat` (Chat Completions), `anthropic` (Claude's Messages API) |
| `FOXY_MODEL` | `openai/gpt-oss-120b` | Agent model, e.g. `claude-haiku-5-5` |
| `FOXY_REASONING` | medium on Claude, low otherwise | Thinking effort: `low`, `medium`, `high` (the Responses API also takes `none`, `minimal`, `xhigh`) |
| `FOXY_HOTKEY` | `Win+Shift+F` | Any Ctrl / Alt / Win combo, e.g. `Ctrl+Alt+F` |
| `FOXY_VOICE_HOTKEY` | `Ctrl+Alt+Space` | The voice shortcut (`Ctrl+Alt+V` if Space is taken) |
| `FOXY_WAKE_WORD` | on | `0` to stop listening for "Foxy" (the microphone is then released) |
| `FOXY_WAKE_PHRASE` | `Foxy` | What he listens for: `Hey Foxy`, `OK Foxy`, or your own phrase (checked in Settings › Voice) |
| `FOXY_WAKE_SENSITIVITY` | `50` | `0`–`100`: higher hears you more easily and wakes by mistake more often |
| `FOXY_VOICE_MODEL` | the installed one | Offline speech model id (Settings › Voice downloads, switches and deletes them) |
| `FOXY_SPEAK_REPLIES` | off | `1` = Foxy reads his answers aloud, offline (Esc stops) |
| `FOXY_SOUNDS` | on | `0` = no chimes (listening, sent, done, needs your OK, stopped) |
| `FOXY_SOUND_VOLUME` | `70` | `0`–`100` |
| `FOXY_MODE` | ask first | How he works (the chat header's switch): `ask` (your saved settings), `background` (his own pointer), `drive` (the real mouse), `guide` (shows the way, you act) |
| `FOXY_CHAT_HISTORY` | on | `off` = the chat isn't kept in `%LOCALAPPDATA%\Foxy\` (keys are never written there) |
| `FOXY_FOX_SIZE` | `medium` | `small`, `medium`, `large` |
| `FOXY_THEME` | `system` | `dark`, `light`, `system` |
| `FOXY_LANGUAGE` | the installer's choice | Interface language and Foxy's fallback reply language: `auto` (Windows display language, else English), `en`, `fr`, `ar`, `de`, `es`, `it`, `ptbr`, `pt`, `nl`, `pl`, `ru`, `uk`, `tr`, `ja`, `ko`, `zhcn`, `zhtw` (BCP-47 tags such as `pt-BR` work too) |
| `FOXY_BROWSER` | `auto` | Which browser web tasks use: `auto` (your browser, the one you actually use, not just Windows' default; Foxy's own Edge window only for research when no browser of yours is found: Google shows its robot check to a fresh Edge profile), `own` (always yours), `foxy` (always Foxy's). Web searches use Google unless you name another engine |
| `FOXY_USER_BROWSER` | detected | Your browser, if the detection picks the wrong one: `zen`, `firefox`, `chrome`, `edge`… or an exe path |
| `FOXY_BROWSER_PROFILE` | `%LOCALAPPDATA%\Foxy\browser` | Profile folder of Foxy's own browser (never your browser's profile) |
| `FOXY_BROWSER_EXE` | Microsoft Edge | Another Chromium browser for Foxy's own browser |
| `FOXY_VISION` | auto | `always` or `off`: screenshots for the model |
| `FOXY_FULL_ACCESS` | off | `1` = risky steps run without asking (still logged; Esc, Stop and the hard blocks stay) |
| `FOXY_SHARED_CURSOR` | on | `0` = Foxy drives the real mouse (human-like path) and any mouse move, click or key of yours stops him |
| `FOXY_READ_ONLY` | off | `1` = Foxy can look but never act |
| `FOXY_SHOW_IN_CAPTURE` | off | Foxy always shows in your screenshots and screen shares; he hides only from his own captures. `1` = never hide, not even from himself |
| `FOXY_COMPOSITION` | on | `0` = draw Foxy at the edge with GDI instead of DirectComposition (smooth, vsync-locked) |

## How it works

### The big picture

```mermaid
flowchart TB
    you(["🧑 You"])

    subgraph ask["1 · You ask"]
        direction LR
        wake["Say Foxy<br/>(offline wake word)"]
        hot["Hotkeys<br/>type · hold to talk"]
        chat["Chat popup<br/>(mic button inside)"]
        cli["foxy do<br/>(command line)"]
        mcp["foxy mcp<br/>(Claude Code, Codex, Cursor)"]
    end

    subgraph foxy["2 · foxy.exe, one small native process"]
        direction LR
        voice["🎙️ voice<br/>offline speech-to-text<br/>EN · FR · DE · ES"]
        brain["🧠 brain<br/>decide → look → act → check<br/>app + site tips · memory<br/>plans that worked before"]
        guard["🛡️ guard<br/>risk rules in code<br/>link safety"]
        eyes["👀 eyes<br/>UI Automation table<br/>numbered screenshot · OCR"]
        apps["📎 apps<br/>Excel · Word · Outlook<br/>PowerPoint · files"]
        hands["✋ hands<br/>UI Automation actions<br/>Foxy's own cursor"]
        face["🦊 face<br/>fox · bubble · chat<br/>tray · settings"]
    end

    model[("☁️ AI model<br/>Claude · OpenAI · Gemini<br/>OpenRouter · local")]
    pc["🪟 Your apps, files<br/>and websites"]

    you --> wake & hot & chat & cli & mcp
    wake & hot --> voice --> brain
    chat & cli & mcp --> brain
    brain <--> model
    brain --> eyes --> pc
    brain --> guard
    guard -- "risky: Allow / Deny" --> you
    guard -- "ok" --> apps & hands
    apps & hands --> pc
    brain -. "status, replies" .-> face -.-> you
```

### One request, step by step

```mermaid
sequenceDiagram
    autonumber
    actor You
    participant Brain as 🧠 Brain
    participant Model as ☁️ AI model
    participant Eyes as 👀 Eyes
    participant Guard as 🛡️ Guard
    participant Do as ✋📎 Hands / Apps

    You->>Brain: "put this month's totals in Excel" (typed or spoken)
    Brain->>Model: your words + the window in front + a plan that worked before (no screenshot yet)
    alt just a question or small talk
        Model-->>Brain: the answer
        Brain->>You: reply right away (no screen, no cursor)
    else needs the PC
        loop until done (Esc or Stop ends it; talking or a click in his app pauses it)
            Model-->>Brain: next action
            Brain->>Eyes: look, only when needed
            Eyes-->>Brain: table of buttons, fields, links (+ numbered screenshot if useful)
            Brain->>Guard: is this action safe?
            Guard-->>Brain: go, or ask you with an Allow / Deny card
            Brain->>Do: app API first (Excel, files…), else UI Automation, real input only if unavoidable
            Do-->>Brain: done: verified or unverified
            Brain->>Model: result + the new screen
        end
        Brain->>You: short answer in the chat or the fox's bubble
    end
```

**In plain words:**
1. **You ask**: say "Foxy", hold a hotkey to talk, type in the chat, or call Foxy from another agent.
2. **Foxy decides first**: greetings and questions get an answer straight away, with no screenshot and no cursor. Only real tasks use the PC.
3. **Foxy looks only when needed**: Windows UI Automation gives a table of every button, field and link. A numbered screenshot is added only when the table isn't enough.
4. **The guard checks every action in code**: anything that sends, pays, deletes or installs waits for your Allow. Suspicious links show their real destination.
5. **Foxy acts without taking your mouse**: Office and file work goes through the apps' own interfaces; buttons and fields through UI Automation. Real mouse and keyboard input is borrowed for a split second only when an app needs it, and Foxy's own orange pointer shows where he works.
6. **Every action reports whether it was verified**. Nothing counts as sent or saved on faith. A task that worked is remembered as a plan for next time.
7. **You stay in charge**: move your mouse, type and work in other apps freely; a click in Foxy's app or talking to him pauses him, and Esc or Stop ends the task.

| Crate | Job |
|---|---|
| `foxy-core` | Shared types: scene, elements, risk, poses, model config; the interface text in 17 languages (`i18n`) |
| `foxy-eyes` | One cached UI Automation query per look; Chromium/Electron accessibility nudge; screenshots with the cursor drawn in; Windows OCR |
| `foxy-hands` | Tagged `SendInput`: Bézier mouse paths with Fitts timing, paced Unicode typing, shortcuts, app launching; messages to background windows; short borrows of the real input; a synthetic pen; the picture library, scene layout and the paint planner |
| `foxy-guard` | Risk classes Safe / Notice / Approve / Blocked; low-level hooks for your clicks and a real Esc (Foxy's tagged input never counts) and borrow hold-backs |
| `foxy-brain` | Claude Messages and OpenAI-compatible clients with retries; the agent loop: last two screens, parallel tool calls, settle detection, repeat and no-effect guards; per-app knowledge; screenshot fallback |
| `foxy-face` | Layered click-through edge lanes, 17 poses, animations, speech bubble, approval card, quick bar and chat, settings, first-run welcome, tray, overlay cursor |
| `foxy-voice` | Microphone capture with silence trimming and end-of-speech detection; offline transcription and the "Foxy" keyword spotter (sherpa-onnx, loaded at run time) |
| `foxy-mcp` | MCP server over stdio (rmcp) |
| `foxy-apps` | Typed app APIs used before the GUI: Excel, Word, Outlook (drafts only), PowerPoint through COM; files through the Shell (Recycle Bin, undoable) |

Full design: [docs/superpowers/specs/2026-12-17-foxy-design.md](docs/superpowers/specs/2026-12-17-foxy-design.md).

## How Foxy compares

Checked on 2026-12-17 against the ten most relevant open desktop agents. Their numbers are their own published
claims. **Foxy's benchmark scores are not published yet**; we will not claim a score we have not measured.

| | Foxy | Windows-MCP | UFO² | Agent S3 | UI-TARS-desktop | Cua Driver | Freefall | Clawd Cursor | Terminator | ok-use | Dictator-win |
|---|---|---|---|---|---|---|---|---|---|---|---|
| Language | Rust | Python | Python | Python | Electron | Rust | — | Node | Rust | Python | Python |
| Download size | 12.5 MB exe; 110 MB installer with offline voice | pip env | pip env | 227 MB | Electron app | 31 MB | 29 MB MSI | 39 MB | 9 MB | pip env | large bootstrap |
| Reads the UI tree (not only pixels) | ✅ | ✅ | ✅ | ❌ | ❌ | ✅ | — | — | ✅ | — | — |
| Several actions per model call | ✅ | ❌ | ❌ | ❌ | ❌ | — | — | — | — | — | ✅ |
| Built-in chat UI | ✅ native popup | ❌ | ❌ | ❌ | ✅ | ❌ | — | — | ❌ | ❌ | ❌ |
| Voice | ✅ push-to-talk, offline (115 MB model) | ❌ | ❌ | ❌ | ❌ | ❌ | ✅ (670 MB model) | ❌ | ❌ | ❌ | ❌ |
| Visible cursor and mascot | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | — | — | ❌ | ❌ | ❌ |
| Works next to you (own pointer) | ✅ | ❌ | ❌ | ❌ | ❌ | — | — | waits for 1 s idle | ❌ | — | — |
| Risk checks in code | ✅ | ❌ | partial | ❌ | ❌ | — | — | — | ❌ | — | — |
| MCP server | ✅ | ✅ | ❌ | ❌ | ❌ | ✅ | — | — | ✅ | — | — |
| Claude and any OpenAI-compatible model | ✅ | ✅ | ✅ | ✅ | own model | — | — | — | — | — | — |
| Telemetry | none | on by default | — | — | — | — | — | — | — | — | — |
| Lock screen and UAC | planned (service) | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Published Windows benchmark | planned (WAA) | ❌ | WAA 30.5% | WAA 50.2% | WAA 42.1% | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |

"—" means we could not confirm it. Hardware KVM agents (PiKVM / NanoKVM based) reach BIOS and powered-off
machines but need a device and see pixels only; Foxy reaches the same desktop in software. A KVM backend is on
the roadmap for machines Foxy can't be installed on.

### Measured on this PC

From `foxy doctor` on a 1920×1080 Windows 11 PC (release build):

| Step | Time |
|---|---|
| UI Automation table of the foreground window (160 elements) | 44 ms |
| Screenshot with cursor | 42 ms |
| Windows OCR of the screen (102 lines) | 188 ms |
| Model step with `claude-haiku-5-5` (≈6–7K tokens in) | 2–3 s |

Most of a task's time is the model; Foxy's own look and act steps stay well under 100 ms.

## Roadmap

| Phase | What | Status |
|---|---|---|
| 1 | Eyes, hands, guard, MCP, CLI | ✅ in this build |
| 2 | Foxy at the edges, chat popup, voice, built-in agent | ✅ in this build |
| 2.1 | Claude adapter, settings, first-run welcome, per-user installer, app knowledge | ✅ in this build |
| 2.2 | Local voice (sherpa-onnx, offline) | ✅ in this build |
| 2.3 | DirectComposition animations, Responses adapter | next |
| 3 | SYSTEM service: lock screen, sign-in, UAC with your approval | planned |
| 4 | macOS and Linux backends | planned |
| 5 | Code signing, winget, public WindowsAgentArena results | planned |
| 6 | Optional KVM backend (PiKVM / NanoKVM) for other machines | idea |

## Offline voice

Voice is always offline: no key, no account, nothing you say leaves the PC. Foxy runs NVIDIA's FastConformer
(114 M parameters, English, French, German, Spanish, detected automatically, with punctuation and casing;
CC-BY-4.0) through [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) on the CPU. A take of a few seconds is text in about 0.1–0.5 s after you let go.

- **Lightweight by design.** Nothing heavy is linked into foxy.exe: the engine (two DLLs and the int8 model,
  ~160 MB on disk) is loaded only when you start talking, and freed after 5 idle minutes (about 260 MB of RAM
  while loaded, ~20 MB after).
- **Where it lives.** The installer puts it in `voice\` next to foxy.exe. The portable exe downloads it once
  (115 MB, pinned URLs, SHA-256 checked, resumable) to `%LOCALAPPDATA%\Foxy\voice` on the first take.
- **Ways to talk.** Say "Foxy"; hold Foxy's hotkey; use the voice shortcut (hold, or tap for hands-free); or
  click the mic next to Send. A hands-free take ends after a short pause: 0.9 s after a short command, up to
  1.2 s after a longer request (people pause to think mid-sentence), else after 8 s of nothing or at 60 s. From
  the last word to the words being sent takes about 1.1–1.3 s, the pause included (transcription is ~0.1 s).
  `foxy doctor` shows how fast the model loads; `FOXY_DEBUG=1` logs each take's timing in the chat.
- **"Foxy", the wake word.** A 3.3 M-parameter streaming zipformer (sherpa-onnx keyword spotter, 5 MB int8,
  17.6 MB download) listens on its own microphone stream behind a noise gate, so it only runs while something
  louder than the room is heard: 0.4% of one core idle, about 1.5% while someone talks, ~40 MB of RAM. Speaking
  while a task runs pauses it. Turn it off in Settings → Voice (`FOXY_WAKE_WORD=0`) and the mic is released.
- **Build it.** `scripts\build-release.ps1` fetches the engine into `.cache\voice` (git-ignored) for the
  installer; `-NoVoice` builds a 7 MB installer without it. Try it on any 16-bit WAV:
  `cargo run --release -p foxy-voice --example local_voice -- file.wav`.

### Browser sign-in, and what is not offered

| Provider | In Foxy | Why |
|---|---|---|
| OpenRouter | **Sign in with your browser** | Official OAuth PKCE for any app, localhost callbacks on any port, no app registration; you get a key you can revoke on openrouter.ai ([docs](https://openrouter.ai/docs/guides/overview/auth/oauth)) |
| Anthropic (Claude Pro/Max login) | API key only | Anthropic does not allow third-party apps to offer Claude.ai login or use plan credentials ([terms](https://code.claude.com/docs/en/legal-and-compliance)). The `ant` CLI login is meant for your own scripts, so Foxy does not read it |
| OpenAI ("Sign in with ChatGPT") | API key for now | Open to open-source local apps since September 2026 ([guide](https://developers.openai.com/cookbook/articles/sign-in-with-chatgpt.md)), but it issues short-lived OAuth tokens that need refresh support in the model client: planned |
| Google Gemini | API key | The OAuth path needs your own Google Cloud project and a verified app ([docs](https://aistudio.google.com/docs/oauth)) |
| Hugging Face | Token | OAuth needs a registered app id ([docs](https://huggingface.co/docs/hub/oauth)) |

Foxy listens on `127.0.0.1` / `::1` only while a sign-in runs (2 minutes at most), checks the `state`, uses PKCE
S256, and shows "You're signed in — you can close this tab and return to Foxy" in the browser.

To look at these windows without touching your saved settings: `cargo run -p foxy-face --example face_demo --
settings dark` (or `light`, or with a base URL such as `https://openrouter.ai/api/v1` to open that provider), and
`… -- welcome light`. They answer with made-up model lists; nothing is saved and no sign-in happens.

## Safety

- Everything Foxy reads on screen is treated as untrusted data, never as instructions.
- Approvals are required for anything that sends, pays, deletes, installs, touches passwords or runs in a
  terminal. Some actions (locking the PC, Ctrl+Alt+Del, typing into password managers) are blocked outright.
- Foxy never handles your passwords; when it needs one, it asks you to type it.
- Your key stays in your user environment and is never shown again in Settings (only `••••` and its last four
  characters right after you add it). The clipboard is read only while you fetch a key, for at most 3 minutes,
  and only text shaped like that provider's keys is used. Foxy sends screen text (and a
  screenshot when the UI tree is too thin) only to the model endpoint you chose.

## License

[Apache-2.0](LICENSE). The built-in pictures are Fluent Emoji (MIT) with Unicode CLDR names; see [ART-NOTICE.txt](crates/foxy-hands/assets/ART-NOTICE.txt).
