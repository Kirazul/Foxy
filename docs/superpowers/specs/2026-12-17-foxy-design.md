# Foxy — design spec

Date: 2026-12-17 · Status: draft for review · Owner: Kira

Foxy is a native Windows agent that sees and uses the whole PC the way a person does: every app, every
browser, the lock screen and UAC prompts. It ships as one small Rust executable with no runtimes, drivers or
extra installs. It works with any model, through its own chat or as an MCP server for other agents. On screen
it is Foxy, a sneaky fox in Matrix shades who lives at the screen edges while the real cursor moves.

---

## 1. Goals, non-goals, success criteria

**Goals**
1. **Universal.** Windows 10 22H2 and Windows 11, x64 and ARM64, any monitor layout and DPI. Classic Win32,
   WinUI/UWP, WPF, WinForms, Qt, Java, Chromium, Firefox, Electron and games-in-windowed-mode all work.
2. **Fastest and most accurate.** The lowest time per step and the highest task success of any Windows
   computer-use agent, measured in public with the same model for everyone (see §13).
3. **Lightweight.** One signed exe, under 12 MB including art. About 0% CPU and under 40 MB RAM when idle.
4. **Any model.** Built-in chat, MCP server, any OpenAI-compatible endpoint, Anthropic, OpenAI Responses,
   local models.
5. **Whole-PC reach.** It also works on the lock screen, the sign-in screen and UAC, through a SYSTEM service,
   with the user's explicit opt-in.
6. **Safe by construction.** Risk is decided in code, not by the model. Risky actions wait for approval, and
   the user can stop everything instantly by touching the mouse or keyboard.
7. **Easy.** Download, run, pick a model, talk. No config files are needed.

**Non-goals (v1)**
- Mac and Linux. These come in phase 4. The core is kept OS-neutral so they stay possible.
- Remote control over the internet. Foxy is local only and opens no inbound network ports.
- Bypassing protections meant to stop software: CAPTCHAs, anti-cheat, DRM, "Administrator protection"
  (KB5120998), or Secure Attention Sequence without the user's own policy opt-in.

**Success criteria**

| Measure | Target |
|---|---|
| Install size | ≤ 12 MB exe (art included) |
| Idle cost | ≤ 0.1% CPU, ≤ 40 MB private memory, 0 wakeups/s from the mascot while idle |
| Cold start to ready | ≤ 300 ms |
| Scene read, warm (focused window) | p50 ≤ 25 ms, p95 ≤ 60 ms |
| Scene update after an action (incremental) | p50 ≤ 8 ms |
| Action → verified result (local part, model time excluded) | p50 ≤ 150 ms |
| WindowsAgentArena, same backbone as competitors | best published score, pass@1 over 3 runs |
| Tokens per step | ≤ 50% of the best competitor on the same tasks |

---

## 2. How people use it

1. **Get it.** Through winget (`winget install Foxy`) or a direct download of `foxy.exe`. The first run asks
   one question: which model. The choices are a key for a cloud model, a local model, or "use me from another
   agent (MCP)". The key is stored with Windows DPAPI.
2. **Talk to it.** **Tap Win+Shift+F** to type, or **hold it** to talk. A small bar opens and you say or type
   what you want ("send the Q4 report to the team"). Foxy peeks in at the edge nearest the work and starts.
3. **Watch it.** The real cursor moves, wearing Foxy's orange arrow. Foxy's speech bubble shows the current
   step. Approvals appear as a card next to him: *Allow* / *Deny*, plus "always for this app" where safe.
4. **Take over at any time.** Moving the mouse or pressing a key stops him at once. He says "your turn" and
   ducks away. **Esc Esc** is an explicit kill switch.
5. **From other agents.** Run `foxy mcp`, or add it to Claude Code, Codex, Cursor and others with one line
   (§8). The same eyes, hands and safety apply.
6. **Away mode (opt-in).** The user can set "you may unlock this PC while I'm away". The service then signs in
   with the stored password, does the job, and locks the PC again (§9).

---

## 3. Architecture

### 3.1 One exe, three roles

```
                    ┌────────────────────────── user session ──────────────────────────┐
  other agents ──►  │  foxy mcp  (stdio, rmcp)  ──┐                                     │
  (Claude Code…)    │                             │ named pipe  \\.\pipe\foxy-<SID>     │
                    │  foxy (agent host) ◄────────┘                                     │
                    │   ├─ brain: model adapters, agent loop, streaming dispatch        │
                    │   ├─ eyes : UIA cache, Chromium, change hooks, DXGI, OCR          │
                    │   ├─ hands: SendInput, cursor path, silent modes, verification    │
                    │   ├─ guard: risk rules, approvals, takeover detection, audit log  │
                    │   ├─ face : Foxy overlay (DirectComposition), chat popup, tray    │
                    │   └─ voice: push-to-talk, VAD, local speech-to-text (optional)    │
                    └───────────────────────────────▲──────────────────────────────────┘
                                                    │ named pipe \\.\pipe\foxy-svc (SYSTEM + user only)
                    ┌───────────────────────────────┴──────────────────────────────────┐
                    │  foxy service  (LocalSystem, optional, opt-in)                    │
                    │   ├─ follows the input desktop: Winlogon / UAC secure desktop     │
                    │   ├─ eyes+hands helper on the secure desktop (DXGI + SendInput)   │
                    │   ├─ starts the agent host in the active session (CreateProcessAsUser) │
                    │   └─ guards: unlock secret (DPAPI), cursor restore, watchdog      │
                    └──────────────────────────────────────────────────────────────────┘
```

- **`foxy` (agent host)** runs per user, at medium integrity, in the user's session. It does almost all of the
  work. If the user approves "run elevated helper", a high-integrity twin handles elevated windows, because
  UIPI stops medium-integrity input from reaching them.
- **`foxy mcp`** is a thin stdio bridge. It holds no state; it connects to the running host, or starts it
  without a window. This keeps one source of truth for safety and one set of warm caches.
- **`foxy service`** is optional and installed only on opt-in. It exists because only SYSTEM can see and drive
  the secure desktops (lock, sign-in, UAC). It uses the Sunshine pattern: duplicate its own token, set
  `TokenSessionId`, then `CreateProcessAsUser` on `winsta0\default` and `winsta0\winlogon`. It follows
  `OpenInputDesktop` + `SetThreadDesktop` on a dedicated window-less thread, uses job objects so children die
  with it, and reacts to `SERVICE_CONTROL_SESSIONCHANGE`.

### 3.2 Inter-process messages

- Transport: named pipes. The DACL allows the owning user's SID and SYSTEM only. `PIPE_REJECT_REMOTE_CLIENTS`
  is set, and every connection is checked with `GetNamedPipeClientProcessId` → process image path and
  signature, plus `GetNamedPipeClientSessionId` to confirm the same session.
- Framing: a 4-byte length plus a `postcard` (serde binary) payload. Versioned enums, with request ids for
  cancellation. Binary keeps the hot path (frames, scene diffs) copy-light.
- There is no TCP listener by default. Optional MCP over streamable HTTP binds to `127.0.0.1` only, with a
  random bearer token written to the user's config folder.

### 3.3 Code layout (Cargo workspace)

| Crate | Job | Depends on |
|---|---|---|
| `foxy-core` | Shared types: Scene, Element, Action, Risk, Event, errors, IPC protocol | serde, postcard |
| `foxy-eyes` | Perception (§4) | windows, core |
| `foxy-hands` | Input and verification (§5) | windows, core, eyes |
| `foxy-brain` | Model adapters, agent loop, prompt building, cost tracking (§6) | reqwest (rustls), tokio, core |
| `foxy-guard` | Risk rules, approvals, takeover, audit log, secrets (§10) | windows, core |
| `foxy-face` | Overlay, mascot animation, cursor skin, tray, chat popup (§11) | windows, core |
| `foxy-voice` | Optional voice component: capture, VAD, speech-to-text, wake word, TTS (§11.4) | sherpa-onnx, core |
| `foxy-mcp` | MCP server (§8) | rmcp, core |
| `foxy-svc` | SYSTEM service (§9) | windows, core, eyes, hands |
| `foxy` (bin) | The single exe: subcommands `run`, `mcp`, `service`, `install`, `doctor` | all |

Rules: each crate has one job and a small public API. The OS-specific parts live behind traits in `foxy-core`
(`Perceiver`, `Actuator`, `Overlay`), so the Mac and Linux ports in phase 4 are new crates, not rewrites.

### 3.4 Threads and timing

- **UIA thread**: a dedicated MTA thread, since UI Automation calls must not run on a UI thread. It owns
  `IUIAutomation` and its caches.
- **Hook thread**: `SetWinEventHook` (out-of-context) and UIA event handlers feed a change queue.
- **Capture thread**: DXGI Desktop Duplication, one per output, started only when pixels are needed.
- **UI thread**: the overlay, tray and chat popup. It never blocks on anything above.
- **Async runtime**: tokio current-thread for model I/O and IPC. Model streaming never touches the UI thread.
- Every thread is per-monitor DPI aware V2 (`SetThreadDpiAwarenessContext`), so all coordinates are physical
  pixels end to end.

---

## 4. Eyes: perception

The model sees a **scene**: a compact, numbered table of what is on screen and actionable. A picture is
added only when the table is not enough.

### 4.1 Layers, fastest first

1. **UI Automation, cached.** One `FindAllBuildCache` call with a `CacheRequest` of 6–8 properties: Name,
   ControlType, BoundingRectangle, IsEnabled, IsOffscreen, HasKeyboardFocus, AutomationId, plus a pattern
   availability bitmask. This replaces hundreds of cross-process calls with one.
   - Lower `TransactionTimeout` (default 20 s) and `ConnectionTimeout` (default 2 s) through `IUIAutomation2`,
     so one hung app can't freeze Foxy.
   - Check `IsHungAppWindow` first and say "app not responding" instead of waiting.
   - Walk only the foreground window and the taskbar/tray by default; other windows are summarised by title
     and process.
2. **Chromium and Electron.** Chromium builds its accessibility tree only when asked. Send `WM_GETOBJECT` to
   `Chrome_RenderWidgetHostHWND` once to switch it on; since Chrome 138 its native UIA provider is complete
   enough to use directly. Electron apps get the same nudge. If a web view is still empty after the nudge,
   fall through to pixels.
3. **Change tracking.** WinEvents (`EVENT_OBJECT_*`, `EVENT_SYSTEM_FOREGROUND`) and UIA structure-changed
   events mark subtrees dirty. Only dirty subtrees are re-cached (`BuildUpdatedCache`). Each scene carries a
   `scene_revision`; actions name the revision they were planned against, and a stale revision is refused.
4. **Pixels: DXGI Desktop Duplication.** It gives dirty rects and move rects for free, so only changed regions
   are re-read. It runs as LocalSystem on secure desktops too. `DXGI_ERROR_ACCESS_LOST` (mode change,
   desktop switch, full-screen app) recreates the duplication.
   - The cursor is not part of the duplicated image. Foxy takes its shape and position from
     `GetFramePointerShape` and composites it into every screenshot, so **the model always sees the mouse**.
5. **Text in pixels: Windows.Media.Ocr.** It is part of Windows, adds no size, and runs only on changed
   regions without accessible text (canvases, remote desktops, games). Inputs are kept under its ~2600 px
   limit by tiling.
   - Optional download for hard cases: PP-OCRv5 (ONNX, via DirectML).
6. **Icons without names (optional download).** OmniParser `icon_detect_v3` (YOLO, MIT licence), run only when
   a region has clickable-looking pixels but no accessible element.

Rejected: Windows AI TextRecognizer (needs an NPU, so it isn't universal), and Windows.Graphics.Capture for
secure desktops (it can't capture them).

### 4.2 What the model receives

```
scene r=8812 window="Outlook — Inbox" app=olk.exe dpi=150% monitors=2 focus=#14
#3  button  "New mail"            [34,88 120x32]
#14 edit    "Search"  value=""    [410,60 380x30]  focused
#27 listitem "Q4 report — Dana"   [300,212 900x56]  selected=false
… (61 more, collapsed: 40 list items "…")
changed since r=8790: +#27 ~#14(value) -#9
```

- One line per element, with a stable short id. Ids survive re-reads, because they are keyed by UIA
  RuntimeId plus a fallback hash of role, name and rect.
- Long lists are collapsed and expand on request (`expand #id`).
- **Diffs, not repeats.** After the first step the model gets only what changed, plus the focused element.
- **Images only when they help.** A screenshot (cursor included) is attached when the table is thin (few named
  elements, a canvas, or a web view that stayed empty), on the model's request, or as a crop around the target
  for visual checks. Images are downscaled to the model's best input size, and crops are preferred over full
  screens.
- **Untrusted text.** Everything read from the screen is marked as data. The system prompt says so, and the
  guard (§10) never takes permission from it.

### 4.3 Waiting without sleeping

Foxy never sleeps a fixed time. Readiness is a **settle** check: the scene is ready when two reads 50 ms
apart are equal, or when an `until` condition holds. Conditions:
- `ax_contains "text"` / `ax_absent "text"`: an element appeared or disappeared.
- `focus #id`: focus moved to an element.
- `pixels_stable region`: no change in the region for a set time.
- `frame_changed region`: anything in the region changed.
- `window "title"`: a window opened.

Every wait has a timeout and reports what it saw when it gives up.

---

## 5. Hands: actions

### 5.1 Two ways to act

**Visible mode (default).** It uses the real mouse and keyboard through `SendInput`, which is what the user
asked for: you watch the cursor travel.
- **Cursor path**: a curved, human-like path with slow-fast-slow timing. Duration grows with distance and
  shrinks with target size (Fitts' law), and the end has a small settle. A click takes about 300–600 ms in
  all, fast but readable.
- **Typing**: short text is sent as Unicode `KEYEVENTF_UNICODE` in bursts. Each burst is paced by a
  `SendMessageTimeout(WM_NULL)` round-trip to the target, so input never outruns a slow app (ok-use's trick).
  Long text goes through the clipboard, which is saved and restored around the paste.
- **Marked input**: every injected event carries Foxy's `dwExtraInfo` tag. A low-level hook uses it to tell
  Foxy's input from the user's (§10.3).

**Silent mode (opt-in, per task).** It acts without moving the cursor, so the user can keep working. It tries,
in order:
1. **UIA patterns**: Invoke, Toggle, Value, SelectionItem, ExpandCollapse, Scroll.
2. **MSAA** `DoDefaultAction`.
3. **Window messages** chosen per window class (`BM_CLICK`, `WM_SETTEXT`, …).

A cover hit-test (`WindowFromPoint` at the target centre) checks that nothing sits on top before a physical
fallback. Silent mode is never used for risky actions; those always act visibly.

### 5.2 Plans, not single clicks

The model may send a **batch**: a short plan with local waits, run without a model round-trip in between.

```json
{"rev": 8812, "steps": [
  {"click": "#14"}, {"type": "Q4 report"}, {"key": "Enter"},
  {"until": {"ax_contains": "Q4 report — Dana"}, "timeout_ms": 4000},
  {"click": {"name": "Q4 report — Dana", "role": "listitem"}}
]}
```

- Each step is checked by the guard before it runs. The batch stops at the first failed step, a risky step
  (which waits for approval), a takeover, or a stale target.
- **Stream dispatch.** With streaming models, each step starts as soon as its line has arrived and passed the
  guard, while the model is still writing the rest (freefall's idea). A stream guard stops the batch if the
  stream breaks off mid-step.
- **Results are diffs.** Each step returns `after`: what changed in the scene. A step that changed nothing is
  flagged and is never blindly repeated (RepeatGuard).

### 5.3 Targets

A target can be an element id, a role plus name query, text from OCR, or raw coordinates (last resort).
Before acting, Foxy re-checks the target: same RuntimeId, rect still on screen, not covered, enabled. Clicks
aim at the element's clickable point, not its corner.

---

## 6. Brain: models and the agent loop

### 6.1 Adapters

Three adapters cover almost every provider:

| Adapter | Covers |
|---|---|
| **Chat Completions** (base URL configurable) | OpenAI-compatible APIs: OpenRouter, DeepSeek, Groq, Together, Mistral, Gemini's OpenAI endpoint, LM Studio, llama.cpp server, Ollama, vLLM |
| **Anthropic Messages** | Claude models, including prompt caching, extended thinking and the computer-use-style image input |
| **OpenAI Responses** | OpenAI reasoning models, including encrypted reasoning items |

- Opaque fields are echoed back exactly as received: reasoning items, thinking signatures, DeepSeek
  `reasoning_content`.
- Streaming is used everywhere. Tool calls are parsed as they stream so batches can start early (§5.2).
- Prompt caching is used wherever the provider has it. The system prompt and tool schema come first and stay
  byte-stable so the cache keeps hitting.

### 6.2 Presets (editable)

| Preset | Default model | Why |
|---|---|---|
| Best | Claude Opus 5.5 | Highest success on long, messy tasks |
| Balanced | Claude Sonnet 5.5 or gpt-6.2-sol | Near-best success at a fraction of the cost |
| Cheapest | DeepSeek V4.1 Flash | Cheap, fast, strong with the table-first scene |
| Local | Qwen3.5 9B Q4_K_M on llama.cpp (`--jinja`) | Fits the 8 GB RTX 5060 Ti; private and offline |

Model ids are looked up and checked against the provider at setup, not hard-coded.

### 6.3 The loop

1. Build context: the goal, a short memory of finished steps, the latest scene or diff, and an image only if
   §4.2 says so.
2. The model answers with a batch, a question for the user, or `done` with a summary.
3. Run the batch (§5.2) and collect `after` diffs.
4. Repeat. **Finish on success**: when the goal's success check (stated by the model in step 2 and checked
   locally) holds, stop without another model call.

Older steps are compacted into one-line summaries, and old images are dropped first. Every step records
tokens, cost, time and a screenshot for the audit log.

---

## 7. Speed: where the time goes and how we cut it

| Cost | Typical competitor | Foxy |
|---|---|---|
| Reading the screen | Full UIA walk or full screenshot every step (100 ms – 2 s) | One cached call, then dirty subtrees only (≤ 25 ms, then ≤ 8 ms) |
| Waiting | Fixed sleeps (0.5–2 s per step) | Settle and `until` checks; returns the moment it's ready |
| Model round-trips | One per click | One per batch; stream dispatch overlaps model and action |
| Tokens | Full tree or screenshot every step | Table first, diffs after, crops not full screens |
| Process overhead | Python/Node/Electron runtimes (29–187 MB) | One native exe, no runtime |

---

## 8. MCP server

`foxy mcp` exposes the same eyes, hands and guard to any MCP client, over stdio by default (rmcp,
`transport-io`). Optional streamable HTTP on `127.0.0.1` uses rmcp's `transport-streamable-http-server` plus
a token.

| Tool | Does |
|---|---|
| `scene` | The current scene table, or the diff since a revision; options for window, depth and expansion |
| `screenshot` | Full screen, a monitor, a window or a region, with the cursor drawn in; optional grid overlay |
| `act` | One action (click, type, key, scroll, drag, focus window, launch app) |
| `batch` | A plan with `until` waits (§5.2) |
| `wait` | Wait for a condition |
| `find` | Search elements by role, name or text, including OCR |
| `windows` | List and focus windows, monitors and their DPI |
| `ask_user` | Show a question in Foxy's bubble and return the answer |

Every tool call passes the same guard (§10). The client's identity is shown in Foxy's bubble ("Claude Code is
driving"). Setup is one line per client; for example, for Claude Code:
`claude mcp add foxy -- foxy mcp`.

---

## 9. Lock screen, sign-in and UAC (service)

This whole part is opt-in, behind a clear switch: "Let Foxy work on the lock screen and approve prompts I
allow".

- **Seeing and acting on secure desktops.** The service runs a helper on the input desktop. It uses DXGI
  duplication and `SendInput` from a SYSTEM thread attached to that desktop, both of which work on Winlogon and
  the UAC consent desktop. UIPI failures are silent, so every secure-desktop action is verified by re-reading.
- **Unlocking (away mode).** The password is stored with `CryptProtectData` as SYSTEM, without the
  local-machine flag, with extra entropy, in `%ProgramData%\Foxy\` with a SYSTEM-only ACL.
  - The password is used because Windows Hello PIN entry is unreliable for software.
  - The lock screen is dismissed by sending input on the Winlogon desktop. `SendSAS` (Ctrl+Alt+Del) needs the
    `SoftwareSASGeneration` policy; Foxy asks before setting it and explains what it changes.
- **Presence.** Foxy only unlocks when the user is away. It checks `GetLastInputInfo` in the user's session,
  `SHQueryUserNotificationState` (presentations, full screen), and whether audio, camera or microphone is in
  use. When the job is done it relocks with `LockWorkStation` from the user session.
- **UAC.** Foxy can read the consent prompt (app name, publisher, verified or not) and show it to the user. It
  clicks *Yes* only when the user approves that exact prompt in Foxy's chat or on their phone; that is
  phase 3, and the phone path must not weaken this. It never approves on its own, and never on an unverified
  publisher without a second confirmation.
  - "Administrator protection" prompts (Windows Hello–backed) are treated as impossible for software. Foxy
    asks the user to approve them by hand.
- **Cursor safety net.** If the agent host dies while wearing Foxy's cursor, the service restores the system
  cursors (`SystemParametersInfo(SPI_SETCURSORS)`).

---

## 10. Guard: safety

### 10.1 Risk is decided in code

Every action is classified **before** it runs, from facts, not from what the model says:

| Level | Examples | Behaviour |
|---|---|---|
| Safe | Read, scroll, focus, type into a search box | Runs |
| Notice | Typing into a form field, opening an app | Runs; logged; shown in the bubble |
| Approve | Send, Pay, Buy, Delete, Install, Submit, Publish, Sign out, Format; any UAC prompt; typing into a password field; closing unsaved work | Waits for the user's Allow |
| Blocked | Typing stored secrets into a site that isn't theirs; disabling security tools | Refused, with a reason |

Signals used: the target's role and name (button "Send", "Pay now"), the window and process (bank, password
manager, settings), field types (password, credit card), the keyboard shortcut (Ctrl+Enter in a mail app,
Delete), and the destination of a drag. Rules are data files, so they can be updated without a new release.

### 10.2 Approvals bound to the exact target

An approval names the window, the element RuntimeId and a hash of the pixel patch around it. Right before the
click Foxy checks all three again. If anything changed (the page re-rendered, a different dialog appeared),
the approval is void and Foxy asks again. "Always allow in this app" exists only for Notice-level actions,
never for Approve-level ones.

### 10.3 The user always wins

- A low-level keyboard and mouse hook sees all input. Input without Foxy's `dwExtraInfo` tag, or input without
  the `LLKHF_INJECTED` flag, is the user. On the user's first movement Foxy cancels the batch, gives the cursor
  back (restoring the normal arrow skin), and says "your turn". He resumes only when asked.
- **Esc Esc** is a global kill switch. A tray click toggles pause.
- Foxy never fakes the injected flag and never hides from the user's own tools.

### 10.4 Records and secrets

- Audit log per task: each step's action, target, risk level, approval, model, tokens and cost, plus a
  thumbnail and a full screenshot. Stored locally in `%LOCALAPPDATA%\Foxy\runs\`, with size-capped rotation
  (default 1 GB). A run can be replayed as a slideshow.
- API keys are stored with DPAPI (user scope). Keys never appear in logs, screenshots sent to models, or
  crash reports.
- Password fields are masked in every screenshot sent to a model and in the audit log.
- Network traffic goes only to the chosen model endpoint, plus update checks, which can be switched off.
  There is no telemetry by default.

---

## 11. Face: Foxy, the cursor and the panel

### 11.1 Foxy at the edges

Design approved in `brand/foxy/preview.html`.

- **Never fully visible.** Each edge has a lane: a small, top-most, click-through window
  (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP`)
  glued to that edge. Foxy slides inside it, so the window clips him exactly like the screen edge does.
- **One art set, four edges.** The right-edge poses mirrored make the left edge. The bottom-edge poses turned
  180° make the top edge, where he hangs upside down.
- **Screen aware.**
  - Monitors: Foxy appears on the monitor of the window he is working on (`EnumDisplayMonitors`,
    `GetDpiForMonitor`), and re-renders crisp on DPI changes (`WM_DPICHANGED`).
  - Taskbar: he never covers it. He pops up from its top, which acts as the floor (`SHAppBarMessage
    ABM_GETTASKBARPOS`, auto-hide aware), and the work area comes from `SystemParametersInfo(SPI_GETWORKAREA)`.
  - Full-screen apps, games and presentations: he hides (`SHQueryUserNotificationState`).
  - Edge choice: he picks the closest edge where his lane does not cover the target (with padding), prefers
    to stay on his current edge, and slides along it to follow the work.
  - He ducks when the user's own cursor comes within 30 px, and returns after it leaves.
  - **He never sees or clicks himself.** His windows are excluded from capture
    (`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`).
  - Streamer mode keeps him visible in OBS. Instead of the capture exclusion, Foxy then masks his own lane
    rects out of the scene and screenshots.
- **States → poses.**

| Agent state | Pose | Extra |
|---|---|---|
| Starting / noticed something | peek | ears-first entrance |
| Reading, planning | think | slow glint on the shades |
| Acting, typing | type | typing jitter, green glyphs |
| Found it | curious | — |
| Needs approval | ask | approval card |
| Success | happy | glint |
| Something failed | puzzled | the bubble says what failed |
| Silent mode | shh | — |
| Leaving, user took over | bye | anticipation, then zip out |

- **Animation engine.** Built on DirectComposition through the `windows` crate. Pose images are decoded once
  per DPI into GPU surfaces, so a pose change is a surface swap with a 140 ms crossfade.
  - Slides, breathing, overshoot and ducking are `IDCompositionAnimation` curves that **DWM** evaluates. Foxy's
    process does no per-frame work, which is how idle CPU stays at zero.
  - Timings match the preview:

| Motion | Timing |
|---|---|
| Entrance | 280 ms to 36% visible, 340 ms pause, 460 ms overshoot to 100% |
| Exit | 22% anticipation lean, then 400 ms ease-in |
| Breathing | 3.2 s cycle, 1.2–1.6% scale |
| Pose swap | 240 ms squash and pop |

  - `prefers-reduced-motion`: the Windows setting "Animation effects" off switches all of these to fades.
- **Speech bubble and approval card.** Both are drawn with DirectWrite on the screen-centre side of Foxy, and
  clamped to the work area. Text types out at 14 ms per character. Buttons are real and keyboard reachable,
  and the approval card takes focus without stealing it from the target window.

### 11.2 The cursor

`brand/foxy/cursor.svg` is a modern stemless orange arrowhead with a white rim. It is shipped as a
multi-size `.cur` (32, 48, 64, 96, 128 px, matching cursor size and DPI).
- While Foxy drives in visible mode, it replaces the system arrow (`SetSystemCursor` with a copy).
- On stop, takeover, crash or exit, the normal cursors come back (`SPI_SETCURSORS`), with the service
  watchdog as a backstop.
- A faint orange comet trail is drawn on the overlay while the cursor moves fast.
- Silent mode never changes the cursor.

### 11.3 The chat popup

A compact, calm popup in the spirit of Claude's quick-entry window, but smaller, and fully native so it opens
instantly. (Claude's design is studied only from what is visible on screen; we don't copy its code, fonts or
assets, and decompiling the Claude app is not needed.)

- **Two sizes.**
  - **Bar**: 560 × 56 px, rounded 16 px, centred low on the active monitor. It has the input ("Ask Foxy…"),
    a mic button, a small model chip and send. Enter sends, and the bar shrinks into Foxy's bubble as he
    peeks in.
  - **Card**: 400 × 520 px, docked beside Foxy's edge, for when you want to see more. It shows the
    conversation, each step as one line with a tiny thumbnail, approvals inline, the cost of this task and a
    stop button.
  - Esc hides either one; the task keeps running.
- **Look: Claude's style, Foxy's identity** (user rule, 2026-12-17). Every Foxy surface (popup, card,
  bubble, approval card) follows Claude's desktop look: warm neutrals, calm spacing, serif for the
  assistant's voice. Foxy orange replaces Claude's clay as the only accent.

  | Token | Dark | Light |
  |---|---|---|
  | Surface | #262624 | #FAF9F5 |
  | Raised / composer | #30302E | #FFFFFF |
  | Hairline border | #3E3E3B | #E3E1DA |
  | Text / secondary / muted | #FAF9F5 / #C2C0B6 / #8F8D86 | #141413 / #5E5D59 / #8F8D86 |
  | Accent (Foxy orange) | #FF8A1F, hover #F27A0F, pressed #E06A00 | same |

  - Corners 16 px (windows), 12 px (composer), 8 px (buttons); 1 px hairlines, no heavy shadows.
  - UI text Segoe UI Variable 14 px, two weights. Foxy's own words in a serif voice (Georgia 14.5 px), like
    Claude's replies; the user's words in sans in a raised rounded box.
  - Composer like Claude's: Foxy avatar on the left, input, round orange send button with a white arrow
    (muted when empty); while listening it becomes a pulsing orange mic dot with "Listening…".
  - Accent used sparingly: send, focus ring, listening, Allow. Sentence case; no exclamation marks.
  - Theme follows the system; short, calm motion: 120 ms fade plus an 8 px rise.
- **Built native, not a web view.** This is a change from WebView2, which would cost 80–150 MB of memory and
  a slow first open; that breaks "instant and lightweight".
  - Direct2D + DirectWrite draw the frame and the conversation. The renderer handles a markdown subset: bold,
    italic, inline code, code blocks, lists and links.
  - DirectComposition gives smooth resizing. The text input is the system RichEdit control (`msftedit`), so
    IME, spell check, selection, undo and screen readers all work for free.
  - The popup exposes its own UI Automation tree, so it is accessible, and Foxy can read his own UI in tests.
- **Budget.** It opens in under 50 ms from the hotkey, adds under 8 MB of memory while open, and releases its
  surfaces when hidden.
- **Tray.** A fox icon whose colour shows the state (idle, working, waiting, paused). The menu has Open,
  Pause, Settings, Runs, Quit.

### 11.4 Voice

The rule is: **tap** the hotkey to type, **hold** it to talk. Release to send. Free, offline and private.

- **Engine.** `sherpa-onnx` (official Rust crate; Windows is tested; static link), run in a separate,
  optional `foxy-voice` component. The base exe stays small and voice costs nothing until it is enabled.
  - Silero VAD trims silence and ends the take automatically if you stop talking.
  - Audio comes from WASAPI shared mode, 16 kHz mono, and is never written to disk.
- **Models (downloaded on first use, with a SHA-256 check).**

| Choice | Model | Size (approx.) | Why |
|---|---|---|---|
| Default for English and 25 European languages (incl. French) | NVIDIA Parakeet TDT 0.6B v3, int8 | ~0.7 GB | Top open accuracy and very fast; CC-BY-4.0 |
| Any other language (e.g. Arabic) | Whisper large-v3-turbo, int8 | ~0.8 GB | 99 languages; MIT |
| Low-end PCs | Moonshine base (English) | ~60 MB | Tiny and fast on CPU; MIT |
| Cloud | The chosen model's own audio input, if it has one | 0 | No download; audio then leaves the PC, so the user must choose it |

  - "Auto" picks from the user's Windows display language and RAM. The choice and its trade-off are shown in
    Settings.
  - Accuracy boost: before sending, the text is shown in the bar for 600 ms so a wrong word can be fixed. App
    and window names on screen are passed as hotwords, so "open Outlook" is not heard as "open out look".
- **Wake word (optional, off by default).** "Hey Foxy" via sherpa-onnx keyword spotting (a few MB, always
  local). It stays off unless the user turns it on, because it means listening all the time.
- **Spoken replies (optional).** Short status lines are spoken with a local sherpa-onnx TTS voice (Kokoro or
  Piper, small download) or Windows' built-in voices. Off by default.

### 11.5 Art pipeline

- Sources are the Gemini sheets in `brand/foxy/source/`. `tools/cutout.py` keys out the green, finds the
  poses, makes the edge cut straight and removes drawn edge lines.
- The build step re-encodes poses as lossless WebP at 512 px tall (about 1.5–2.5 MB for all), and embeds them.
  The renderer scales them once per DPI with a high-quality filter (WIC Fant).
- The art was made with the user's own Gemini account. Before public release, confirm the image-use terms
  for commercial redistribution and keep the source prompts in the repo.

---

## 12. Files and settings

| What | Where |
|---|---|
| Settings | `%APPDATA%\Foxy\config.toml` (written by the panel; hand editing is optional) |
| Logs and runs | `%LOCALAPPDATA%\Foxy\logs\`, `%LOCALAPPDATA%\Foxy\runs\` |
| Optional models (OCR, detector, voice) | `%LOCALAPPDATA%\Foxy\models\`, downloaded on demand with a SHA-256 check |
| Service secret | `%ProgramData%\Foxy\secret.bin` (SYSTEM only) |
| MCP HTTP token | `%APPDATA%\Foxy\mcp-token` |

`foxy doctor` checks everything: UIA access, screenshots, OCR, the microphone, DXGI per monitor, the service, model reachability, the
hotkey, and the cursor restore. It prints a plain report.

---

## 13. How we beat each competitor

Checked on 2026-12-17. Their numbers are their own published claims; Foxy's columns are **targets until our
benchmark runs publish them** (§14). We never claim a win we have not measured.

### 13.1 The top 10 desktop agents

| Project | Stack, size | Published results | Their weak spot | Foxy's answer |
|---|---|---|---|---|
| Windows-MCP (13k★) | Python | none | Telemetry on by default; full re-reads | Native, no telemetry, incremental scene |
| UFO² (Microsoft) | Python | WAA 30.5% (o1), OSWorld-W 32.7% | Heavy setup; one model call per action | Batches with `until` waits; same UIA+vision hybrid |
| Agent S3 | Python, 227 MB installer | WAA 50.2% (56.6% best-of-N), OSWorld 72.6% | Vision only, so slow and token-hungry | UIA table first, pixels only when needed; best-of-N for high-stakes tasks |
| UI-TARS-desktop | Electron | WAA 42.1%, OSWorld 42.5% | Archived; tied to its own model | Any model, maintained |
| Cua Driver | Rust, 31 MB | none for Windows | AGPL OmniParser extension | Apache-2.0; we adopt its `capture_id` stale-screen contract |
| Freefall | 29 MB unsigned MSI (Windows preview) | none | Parakeet voice is a 670 MB download | Voice in v1 is a cloud call (0 MB); local voice is optional (§11.4) |
| Clawd Cursor | Node, 39 MB | none | Waits for 1 s of user idle before acting | Takeover hooks stop it instantly instead; we adopt its `<untrusted-screen-content>` tagging |
| Terminator | Rust, 9 MB | none | Stale; a library, not an agent | Full agent, chat, voice, mascot |
| ok-use | Python | none | Cannot reach the secure desktop | Service-backed lock screen and UAC (phase 3) |
| Dictator-win | Python | none | Huge bootstrap | One small exe, nothing to install |

**Gaps in the whole field, which Foxy targets:** no lock-screen or UAC support; nothing small and native with a
real UI; UIA-based tools publish no benchmarks; telemetry on by default; one model round-trip per action.

### 13.2 KVM-based agents (hardware eyes and hands)

These drive a PC from outside through an IP-KVM box (PiKVM, NanoKVM, GL.iNet Comet, BliKVM, JetKVM): HDMI
capture for eyes, USB HID for hands. Their big strength is reach: BIOS, boot, lock screen, any OS, nothing
installed on the target. The cost is hardware, pixels only (no accessibility tree), and video latency.

| Project | What it is | Idea Foxy adopts |
|---|---|---|
| Sipeed NanoKVM-Pro CUA | Experimental agent built into the device | — (device-locked) |
| kvm-pilot | MCP over KVM + BMC (Redfish/IPMI) + SSH, with gating and audit | **Read-only mode** for a cautious first setup (`FOXY_READ_ONLY=1`, phase 1) |
| kvm-bridge | Hardware-agnostic bridge (GLKVM, PiKVM, JetKVM, NanoKVM, VNC) with human pause/takeover | Human takeover as a first-class state (already in §10.3) |
| HandsOn | One MCP interface "from BIOS to desktop" | One tool surface regardless of backend: the same MCP tools over a future KVM backend |
| kvm-cli | Agent-first CLI for GL.iNet/PiKVM with screenshot grounding | Grounding into an element table when UIA is blind (§4.1 pixel layer) |
| AgentHands (PiKVM) | Default-deny policy gate and full audit trail | Audit log of every action (§10.4) |
| mcp-kvm, agentkvm | Early-stage MCP/CLI for BliKVM/PiKVM/NanoKVM | — |

**Foxy's position.** The user asked for zero hardware, so Foxy reaches the lock screen and UAC in software
through the SYSTEM service (§9), which KVM tools need a box for. Where Foxy cannot reach (BIOS, a powered-off
PC, another OS), a later **remote backend** can drive a PiKVM/NanoKVM through its HTTP API with the same
tools, guard and mascot. That backend is phase 5+ and optional; it is never needed on the user's own PC.

---

## 14. Testing and benchmarks

**Tests that run on every build**
- Unit tests per crate: scene diffing, id stability, risk rules, batch parsing, adapters (recorded streams,
  including reasoning echo), postcard protocol round-trips.
- **Fixture apps.** A small set of our own test apps covers Win32, WinForms, WPF, WinUI 3, an Electron page
  and a Chromium page. Each has known elements, slow dialogs, hung-window simulation, list virtualisation and
  a fake "Pay" button.
  - Integration tests drive them through `foxy-eyes` and `foxy-hands` and assert scene contents, timings and
    guard decisions.
- Performance tests in CI with budgets from §1. A regression of more than 10% fails the build.
- Mascot tests: lane placement per monitor layout, taskbar position, DPI and full-screen state, checked as
  geometry rather than pixels.

**Benchmarks (release gates)**
- WindowsAgentArena (154 tasks) and WAA-V2 (141), plus OSWorld-W, in VMs. ScreenSpot-Pro for grounding.
- We report pass@1 over 3–5 runs, steps, model calls, tokens, dollars and wall time, with the same backbone
  as each competitor.
- A head-to-head suite of 30 everyday tasks (mail, files, settings, browser forms, Office) runs Foxy and the
  top three competitors with the same model, recorded on video.

---

## 15. Build, release, update

- Toolchain: stable Rust (MSVC target), `windows` crate, release profile `opt-level=3`, `lto="fat"`,
  `codegen-units=1`, `panic="abort"`, `strip=true`.
- Install: `foxy install` copies itself to `%LOCALAPPDATA%\Programs\Foxy`, adds the Start menu entry and
  autostart. With the user's UAC approval, it also installs the service. `foxy uninstall` removes everything,
  restoring cursors and policies.
- Updates: signed delta updates checked daily (optional), verified before swap, with rollback on failed start.
- Signing: an Authenticode certificate is required for SmartScreen trust and for the service. It is a paid
  item, so ask before buying.
- Distribution: winget, GitHub Releases, Scoop.

---

## 16. Phases

| Phase | Delivers | Done when |
|---|---|---|
| 1. Eyes, hands, MCP | `foxy-core/eyes/hands/guard/mcp`, the visible cursor with Foxy's skin, `foxy mcp` working in Claude Code | Fixture tests pass; perf budgets met; a 30-task head-to-head run via MCP |
| 2. Face, chat and voice | Mascot overlay (DirectComposition), tray, chat popup, voice, built-in agent loop with all three adapters and presets | A user can install, pick a model and finish tasks by typing or talking, without MCP |
| 3. Service and away mode | SYSTEM service, secure desktops, unlock and relock, UAC reading and approved clicks | Locked-PC task works end to end with approvals; security review done |
| 4. Mac and Linux | New `eyes`/`hands`/`face` crates behind the same traits | Same MCP tools pass the fixture suite on each OS |
| 5. Release | Installer, signing, updates, winget, public benchmark write-up | Signed release on winget; WAA results published |
| 6. Remote backend (optional) | Drive another machine through a PiKVM/NanoKVM HTTP API with the same tools and guard | BIOS-to-desktop task on a test PC through a KVM |

---

## 17. Risks and open questions

1. **Gemini art rights for commercial release.** Check the terms before shipping publicly (§11.5).
2. **The `foxy` crate name is taken on crates.io.** Publish the crates as `foxy-agent-*` if we ever publish
   them; the exe and brand stay "Foxy".
3. **Secure-desktop automation is sensitive.** Antivirus products may flag a SYSTEM service that injects
   input. Signing, a clear opt-in, and an open-source service crate reduce this; we test with Defender and the
   top three antivirus products.
4. **Chromium accessibility on low-end PCs** can be slow on huge pages. Mitigation: per-tab depth limits, and
   pixel fallback for canvases.
5. **Local model quality.** Qwen3.5 9B handles short tasks; longer tasks may need the Balanced preset. The
   panel says so honestly.
