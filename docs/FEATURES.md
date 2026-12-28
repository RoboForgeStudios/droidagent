# droidagent Feature Reference (v1.2.1)

Complete reference for users and AI coding agents covering the native GPU mirror, engineering Inspector, direct media/clipboard handoff, all 32 MCP tools, CLI options, guardrails, environment variables, and Google ARTEMIS integration.

For a short overview and installation steps, see [README.md](../README.md). For internal architecture and extension guides, see [HANDOFF.md](../HANDOFF.md) and [AGENTS.md](../AGENTS.md).

---

## 1. Native GPU Mirror & Window UX

`droidagent` streams H.264 video from an embedded 26 KB on-device DEX server (`assets/droidagent-server.jar`) directly over ADB without root, helper APKs, FFmpeg, SDL2, or a browser.

### Video & Decoder Pipeline
- **Windows 10/11 (x64):** Hardware D3D11 Media Foundation decoding (`NVDEC` / QuickSync / VCN) with `WGL_NV_DX_interop2` zero-copy VRAM sharing into OpenGL 3.3. Measured CPU on live `1080x2340` video is `~2.6%` active and `~0.48%` on a static screen, with zero external runtime DLLs. Automatically falls back to D3D11 staging NV12 or built-in OpenH264 if interop is unavailable (for example, over RDP or inside VMs).
- **macOS (Apple Silicon / Intel) & Linux (X11 / Wayland):** Built-in `openh264` decoding uploaded into an OpenGL 3.3 I420 YUV shader with zero external codec libraries.
- **Rotation & Aperture Handling:** Restarts the hardware encoder automatically on orientation changes and crops 16-px macroblock padding (`MF_MT_MINIMUM_DISPLAY_APERTURE`) so there is no green border stripe.
- **RAM Ring Buffer:** Keeps up to 30 seconds (8 MB cap) of raw Annex-B H.264 frames in RAM for instant clip export and 2x2 motion storyboards without disk recording overhead.

### Window & Phone Silhouette
- **Floating Phone Silhouette (`Alt+B`):** Per-pixel transparent frameless window with SDF anti-aliased rounded OLED corners, punch-hole cutout, and clickable right-side hardware buttons (`Vol+`, `Vol-`, `Power`). Toggle back to a borderless display anytime with `Alt+B`.
- **Auto-Fit to Monitor Work Area:** On launch, queries `SystemParametersInfoW(SPI_GETWORKAREA)` and `GetDpiForSystem()` on Windows so the full phone silhouette fits cleanly above the taskbar on laptop and scaled displays.
- **Windows Taskbar Pinning:** Running `droidagent.exe` with no arguments opens the native GPU mirror directly. `build.rs` embeds the Win32 PE icon resource (`assets/icons/app_icon.ico`) via `rc.exe`, so pinned taskbar shortcuts keep their icon after the window closes.
- **Clean Exit:** Closing with the toolbar `X` button runs `ServerSession::force_cleanup()` (tears down `adb forward` and terminates the on-device `app_process`) and exits immediately without leaving the console window hung.
- **Optional Web Mode (`--web`):** Runs an embedded Axum HTTP + WebSocket WebCodecs client (`ui/index.html`) for headless, remote SSH, or CI workflows (`--host`, `--port`, `--no-open`).

### Keyboard & Mouse Shortcuts

| Input / Shortcut | Action |
| --- | --- |
| **Left-click & drag** | Live multi-point touch input and smooth scrolling |
| **Right-click** | Android Back |
| **Middle-click** | Android Home |
| **Scroll wheel** | Native `ACTION_SCROLL` |
| **`Ctrl+S`** (or Camera button) | Copy full-resolution screenshot straight to OS clipboard (`~7 ms`, ready for `Ctrl+V`) |
| **`Ctrl+V`** | Paste OS clipboard text directly into the focused Android input field |
| **`Tab`** | Toggle the right-side engineering **Inspector** drawer (`Vitals` / `Audit` / `Logs`) |
| **`Alt+B`** | Toggle floating Phone Silhouette vs borderless screen |
| **`Alt+T`** | Toggle Always on Top |
| **`Alt+X`** | Toggle **UI Bounds** overlay (`Alt+Click` on a node copies its MCP selector) |
| **`Alt+G`** | Toggle **Coord Grid** overlay (`A1..D8` labeled pixel coordinates) |
| **`Alt+P`** | Pause / Resume AI agent input (Human Takeover) |
| **`F11` / `Alt+Enter`** | Toggle fullscreen (`Esc` exits) |
| **Movie button** | Export last 30 seconds of raw H.264 from the RAM ring buffer and copy file path to clipboard |

---

## 2. Engineering Inspector (`Tab`)

Press `Tab` (or click the side-panel icon in the top toolbar) to open the neutral graphite **Inspector** panel alongside the phone canvas.

### Header & Primary Actions
- Displays detected mode badge (`GAME`, `COMPOSE`, `FLUTTER`, `VIEWS`), active decoder (`NVDEC` / `SW`), foreground package/activity, and a manual `Sync` button.
- **`Copy Report`:** Runs a fresh diagnostic pass, saves a PNG screenshot, and copies a structured Markdown packet (environment, vitals, UX findings, filtered logcat, and screenshot path) straight to your clipboard for pasting into Claude Code, Codex, Cursor, or Antigravity.
- **`Capture 2×2`:** Captures 4 live frames spaced over ~1 second, stitches them into a timestamped 2x2 contact sheet (`T+0.00s` .. `T+0.96s`), and copies the image to your clipboard for reviewing animations, transitions, and gameplay.

### Three Tabs

1. **`Vitals`**
   - Live FPS readout, stream bitrate, and sparkline graph.
   - `gfxinfo` metrics: Jank %, total/janky frame count, `p50` / `p90` / `p95` / `p99` frame times.
   - `meminfo` metrics: Total PSS, Java Heap, Native Heap, Graphics MB.
   - Thermal status, display DPI, dark/light mode, and device locale.
   - Health and findings list; clicking a finding highlights the exact bounding rectangle on the live phone screen.

2. **`Audit`**
   - Quick toggles for **`UI Bounds (Alt+X)`** and **`Coord Grid (Alt+G)`**.
   - Live node inspector showing `rid`/`testTag`, `text`, `desc`, class name, bounds, and editable/clickable flags (`Alt+Click` copies an MCP selector).
   - **Z-Order Window Filtering:** On-device `UiEngine` orders visible windows by Z-order (`getVisibleWindowsZOrdered`) and excludes occluded Activity windows hidden behind modal Compose `Dialog`, Paywall, `AlertDialog`, or `BottomSheet` layers.
   - **R8/Release Compose Detection:** Detects Jetpack Compose hierarchies even when R8 obfuscates class names or `testTagsAsResourceId` is absent.
   - **Refined Deterministic Audit Rules:**
     - Small touch targets (`<48dp` using live display DPI), ignoring partially scrolled slivers clipped behind top bars.
     - Descendant accessibility label aggregation (`descendant_label`) to avoid false `missing_a11y_label` warnings on clickable tabs wrapping child `TextView` labels.
     - WCAG 2.1 contrast calculation comparing median background luminance against the furthest 2% foreground pixel tail (reduces false positives on thin fonts).
     - Clickable-over-text and FAB overlap checks (`clickable_obscures_text`, `text_overlap`), downgrading labeled bottom-right FABs over scrollable lists to `info`.
     - Nested card action suppression (e.g. a `⋮` icon button inside a clickable card).
     - Safe-area collisions, blank screen check, and Compose `testTag` coverage.

3. **`Logs`**
   - PID-filtered `logcat` viewer highlighting crashes, `FATAL`, ANR, errors, warnings, `Choreographer` skipped frames, and game/UI engine tags (Unity, Godot, Unreal, Flutter).
   - Filters repetitive Android 17 `setRequestedFrameRate frameRate=NaN` and known OS noise, and deduplicates repeated lines with `(xN)` counters.
   - Bottom device dock with `Back`, `Home`, `Apps`, `Allow` (permission dialog handler), `Power`, inline text input (`Enter` types directly into Android), and **`Clip`** button (copies UTF-8 text to the Android clipboard).

---

## 3. Direct Media Transfer & UTF-8 Clipboard

Designed to remove manual PC-to-phone round trips (such as sending files and captions through Telegram Saved Messages).

### Drag-and-Drop to Gallery (Native Mirror)
- **Phase 1 (Hover):** Drag any local file (video such as `.mp4`/`.mov` or image such as `.png`/`.jpg`/`.webp`) over the mirror window to display a translucent blue drop overlay showing the filename (or file count) and target directory (`/DCIM/droidagent`).
- **Phase 2 (Upload):** Dropping the file pushes it via `push_media_with_progress` to `/sdcard/DCIM/droidagent/`, refreshes its file timestamp (`touch`), and triggers the Android media scanner so it appears first in Gallery, TikTok, Instagram, and YouTube. A floating bottom toast tracks byte-accurate upload progress (`stat -c %s` polling every 110 ms) and shows completion or error status.

### Manual UTF-8 Clipboard (`Clip` Button)
- Paste any UTF-8 text (Cyrillic, multiline captions, emoji, `#hashtags`) into the input box at the bottom of the **Inspector** panel and click **`Clip`**.
- Invokes the on-device `clipboard.set` RPC backed by `IClipboard` reflection (Android API 26-37+), placing the exact UTF-8 string into the Android clipboard without IME/ADB ASCII escaping issues.

### Agent Equivalent (1-Call Handoff)
- **`android_send_post`:** Pushes a local video/image to `/sdcard/DCIM/droidagent/`, writes `caption` + `hashtags` to the Android clipboard as UTF-8, and optionally launches the target app (`launch_package`) in one MCP call.
- **`android_push_media`** and **`android_set_clipboard`** (with optional `paste: true`) are also available individually when you need finer control.

---

## 4. Complete Reference: 32 MCP Tools

`droidagent mcp` speaks JSON-RPC 2.0 (`2024-11-05`) over stdio. Only `adb` is required on the host; no Python or Node runtime is needed.

### Transport & Reliability Guarantees
- **Stdio Isolation:** Every spawned child process (`adb`, `app_process`, browser launcher) sets `Stdin::null()` (and `adb shell -n` for `app_process`) so child processes cannot steal JSON-RPC requests or corrupt MCP stdout.
- **Auto-Reconnect:** If the on-device control socket drops (`os error 10053`, `10054`, `BrokenPipe`, or EOF), `McpState::dispatch_with_reconnect` clears the dead session, reconnects cleanly, and retries once.
- **Foreground Settle Guard:** `android_launch_app` waits up to `wait_ready_ms` (default `2500 ms`) for the target package UI to appear in foreground, and `android_diagnose` resyncs if package and UI tree mismatch.
- **Stale-Screen & Jitter Guards:** `android_tap` and `android_swipe` accept `expect_frame_id` to reject stale-screen inputs, and `android_tap`, `android_swipe`, and `android_scroll` accept `humanize: true` for small natural micro-jitter.

### 4.1 Diagnostics & App/Game Review (6)

| Tool | Parameters & Defaults | Description |
| --- | --- | --- |
| `android_diagnose` | `package` (opt), `include_image` (`true`), `draw_grid` (auto in Game mode), `include_motion` (`false`), `motion_interval_ms` (`320`), `include_ui` (`true`), `quality` (`78`), `max_size` (`1080`) | One-call app and game review: detects mode (Game/Compose/Views/Flutter), live FPS, `gfxinfo` jank/p95, `meminfo` PSS/Graphics, thermal state, PID-filtered `logcat`, UX/WCAG audit, Markdown report, inline JPEG, and optional 2x2 motion storyboard. |
| `android_motion_storyboard` | `interval_ms` (`320`, range `120..1200`), `quality` (`76`), `tile_max_dim` (`540`) | Captures 4 frames over time and returns one timestamped 2x2 inline JPEG to inspect animations, physics, transitions, or flicker. |
| `android_perf_vitals` | `package` (opt) | Returns `gfxinfo` (jank %, p50/p90/p95/p99 ms, slow UI/GPU), `meminfo` (PSS, Java/Native/Graphics MB), thermal state, and stream FPS/bitrate. |
| `android_logcat` | `package` (opt) | Returns recent high-signal logcat entries (crashes, ANR, errors, warnings, Choreographer, engine tags) filtered strictly to the target PID with noise deduplication. |
| `android_ux_audit` | *(none)* | Deterministic UX and layout audit: touch targets (`<48dp`), WCAG contrast, clipping, overlaps, safe-area collisions, blank screen, and Compose `testTag` coverage. |
| `android_compose_audit` | *(none)* | Audits `resource_id` and Jetpack Compose `testTagsAsResourceId` exposure on the current screen. |

### 4.2 Perception & Evidence (4)

| Tool | Parameters & Defaults | Description |
| --- | --- | --- |
| `android_observe` | `settle_quiet_ms` (`0`), `quality` (`75`), `max_size` (`1080`), `max_nodes` (`250`), `draw_grid` (`false`), `include_ui` (`true`), `include_image` (`true`) | Captures the current screen as an inline JPEG decoded from live H.264 (`~10-18 ms`) plus a compact Z-order `displayId`-isolated UI tree. |
| `android_assert_state` | `expect_package` (opt), `expect_text` (opt), `expect_rid` (opt) | Verifies current foreground package, visible text, or `resource_id`/`testTag`. |
| `android_wait_for_change` | `timeout_ms` (`4000`), `settle_quiet_ms` (`200`) | Waits until `frame_id` advances and the screen settles, replacing blind sleep calls after taps, navigation, or uploads. |
| `android_save_clip` | **`path`** (req), `seconds` (`15`, max `30`) | Exports raw H.264 video from the RAM ring buffer to disk in `<1 ms`. |

### 4.3 Semantic Actions (4)

| Tool | Parameters & Defaults | Description |
| --- | --- | --- |
| `android_tap_element` | `text`, `desc`, `rid`, `cls`, `exact` (`false`), `clickable_only` (`false`), `index` (`0`), `timeout_ms` (`2500`) | Finds a visible node on-device by selector and taps its center. Preferred over raw coordinates. |
| `android_type_into` | **`value`** (req), `rid`, `desc`, `text` | Sets text atomically via `ACTION_SET_TEXT` on the matched editable field (or focused field), with key-event fallback. |
| `android_wait_for` | `text`, `rid`, `desc`, `timeout_ms` (`8000`) | Polls until an element matching the selector appears. |
| `android_handle_dialog` | `action` (`"allow"` / `"deny"` / `"dismiss"`), `tap` (`true`) | Detects and handles Android permission and alert dialogs in English and Russian. |

### 4.4 Direct Input & Scrolling (6)

| Tool | Parameters & Defaults | Description |
| --- | --- | --- |
| `android_tap` | **`x`** (req), **`y`** (req), `duration_ms` (`40`), `expect_frame_id` (opt), `humanize` (`false`) | Taps raw pixel coordinates with optional stale-screen guard and micro-jitter. |
| `android_long_press` | **`x`** (req), **`y`** (req), `duration_ms` (`850`) | Long-presses at pixel coordinates for context menus, previews, or drag handles. |
| `android_scroll` | **`direction`** (`"up"` / `"down"` / `"left"` / `"right"`), `distance` (`0.45`, range `0.15..0.85`), `duration_ms` (`550`), `times` (`1`), `humanize` (`false`) | Cardinal scroll anchored away from edge-back gestures so feeds, sound pickers, and galleries do not accidentally navigate back. |
| `android_swipe` | **`x1`**, **`y1`**, **`x2`**, **`y2`** (req), `duration_ms` (`300`), `expect_frame_id` (opt), `humanize` (`false`) | Interpolated swipe between pixel coordinates with optional stale-screen guard and micro-jitter. |
| `android_type` | **`text`** (req), `clear` (`false`) | Types or replaces text in the currently focused Android input field. |
| `android_key` | **`key`** (req: `"home"`, `"back"`, `"enter"`, `"delete"`, `"app_switch"`, `"tab"`, `"escape"`, or numeric keycode) | Sends an Android key event. |

### 4.5 Media, Clipboard & Autonomous Phone Control (6)

| Tool | Parameters & Defaults | Description |
| --- | --- | --- |
| `android_send_post` | **`media_path`** (req), `caption` (`""`), `hashtags` (`""`), `launch_package` (opt), `remote_dir` (`"/sdcard/DCIM/droidagent"`) | One-call handoff: pushes video/image to Gallery, copies UTF-8 `caption` + `hashtags` to Android clipboard, and optionally launches the target app. |
| `android_push_media` | **`path`** (req), `remote_dir` (`"/sdcard/DCIM/droidagent"`), `scan` (`true`) | Pushes a local video or image to the phone, updates timestamp, and triggers media scanning so it appears first in pickers. |
| `android_set_clipboard` | **`text`** (req), `paste` (`false`) | Copies arbitrary UTF-8 text (Cyrillic, emoji, multiline, `#hashtags`) directly to the Android clipboard, with optional `KEYCODE_PASTE`. |
| `android_wake_screen` | `stay_awake` (`false`), `swipe_unlock` (`false`) | Wakes the screen if asleep, reports battery/thermal state, and optionally enables USB stay-awake or performs swipe-to-unlock. |
| `android_list_apps` | `query` (opt), `include_system` (`false`) | Lists installed package names with optional substring filter so agents do not guess package IDs. |
| `android_read_notifications` | `package` (opt), `limit` (`15`) | Reads recent active notifications (`title`, `text`, `package`) for upload completion, login, or alert checks. |

### 4.6 Apps, Mirror & Guardrails (6)

| Tool | Parameters & Defaults | Description |
| --- | --- | --- |
| `android_launch_app` | **`package`** (req), `wait_ready_ms` (`2500`) | Launches an app by package name (enforced by policy allow/deny/confirm rules) and waits until its foreground UI settles. |
| `android_open_mirror` | `port` (`8765`), `browser_tab` (`false`) | Opens a live mirror window attached to the active MCP session. |
| `android_pause` | *(none)* | Pauses AI input actions (Human Takeover). |
| `android_resume` | *(none)* | Resumes AI input actions after pause. |
| `android_device_info` | *(none)* | Returns serial, model, SDK level, resolution, FPS, bitrate, `frame_id`, and pause state. |
| `android_list_devices` | *(none)* | Lists connected USB/Wi-Fi devices and emulators without starting the on-device server. |

### Example Agent Workflows

- **App / Game Review:** Call `android_diagnose` with `include_motion: true` after launching a build. The agent receives live FPS, jank %, PSS/Graphics RAM, PID-filtered logcat, UX/WCAG findings, an inline JPEG (with `A1..D8` grid automatically enabled for games), and a 2x2 storyboard in one round trip.
- **Media + Caption Handoff (Zero Messaging Apps):** Call `android_send_post` with `media_path`, `caption`, `hashtags`, and `launch_package`. The video lands at the top of Gallery and the exact UTF-8 text is ready to paste inside the app.
- **Multi-Step Autonomous Control:** Combine `android_wake_screen`, `android_list_apps`, `android_launch_app`, `android_tap_element`, `android_scroll`, `android_wait_for_change`, and `android_read_notifications` to navigate apps reliably without fixed sleeps.

---

## 5. CLI Commands, Policy Guardrails & Environment Variables

### CLI Subcommands

```bash
# Running with no arguments launches the native GPU mirror directly (ideal for taskbar pinning)
droidagent

# Explicit mirror options
droidagent mirror [--serial ID] [--display-id 0] [--max-size 0] [--bit-rate 12000000] [--max-fps 60] [--policy path/to/policy.toml]

# Optional WebCodecs mirror for remote SSH / CI
droidagent mirror --web [--host 127.0.0.1] [--port 8765] [--no-open]

# Stdio MCP server (32 tools)
droidagent mcp

# Diagnostics, device list, and live latency benchmark
droidagent doctor
droidagent devices
droidagent bench [--serial ID]
```

### Policy Guardrails (`policy.toml`)

See [examples/policy.example.toml](../examples/policy.example.toml) for a template supporting:
- `allow_packages`: Optional strict allowlist (`*` prefix wildcard, e.g. `com.yourcompany.*`). Empty means all non-denied packages are allowed.
- `deny_packages`: Blocklist evaluated first (for example `com.bank.*,com.android.vending`).
- `confirm_packages`: Packages that return `CONFIRM_REQUIRED` on `android_launch_app`.
- `max_actions_per_minute`: Sliding-window rate limit (`RATE_LIMITED` when exceeded; `0` = unlimited).

### Environment Variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `ADB_PATH` | Auto-detected | Explicit path to `adb` / `adb.exe`. |
| `DROIDAGENT_SERIAL` | First authorized device | Target device serial for `droidagent mcp`. |
| `DROIDAGENT_DISPLAY_ID` | `0` | Target Android display ID for `droidagent mcp`. |
| `DROIDAGENT_POLICY` | *(unset)* | Path to TOML policy file (overrides env policy variables in `mcp`). |
| `DROIDAGENT_ALLOW_PACKAGES` | *(empty = allow all)* | Comma-separated allowlist with trailing `*` wildcard support. |
| `DROIDAGENT_DENY_PACKAGES` | *(empty)* | Comma-separated blocklist evaluated before allowlist. |
| `DROIDAGENT_CONFIRM_PACKAGES` | *(empty)* | Comma-separated packages requiring confirmation before launch. |
| `DROIDAGENT_MAX_RPM` | `0` (unlimited) | Maximum agent actions per 60-second sliding window. |
| `DROIDAGENT_SW_DECODE` | `0` | Set to `1` to force `OpenH264` software decode on Windows. |
| `DROIDAGENT_NO_GPU_INTEROP` | `0` | Set to `1` to disable `WGL_NV_DX_interop2` and use staging NV12 (useful over RDP/VMs). |
| `DROIDAGENT_DEBUG_DEC` | `0` | Set to `1` to log Media Foundation / DXVA / aperture / latency details to stderr. |

---

## 6. Google ARTEMIS Integration (`83x` Faster Screen Capture)

`droidagent` ships a drop-in driver for Google ARTEMIS at [`integrations/artemis/droidagent_driver.py`](../integrations/artemis/droidagent_driver.py). Enabling `ARTEMIS_DRIVER=droidagent` replaces `adb screencap` and `uiautomator dump` inside ARTEMIS with live H.264 snapshots and warm Z-order UI trees while keeping ARTEMIS's LLM logic unchanged.

Measured live on **Samsung Galaxy S23 (`1080x2340`, USB)**:

| Metric | Stock `AndroidAdbDriver` | `DroidAgentDriver` | Improvement |
| --- | ---: | ---: | ---: |
| `connect()` (one-time startup) | `31.1 ms` | `1,312.0 ms` | Amortized on step 1 |
| Warmup `get_screen_data()` | `1,499.2 ms` | `57.2 ms` | `26x` faster |
| Average `get_screen_data()` | `1,547.8 ms` | `18.6 ms` | **`83.1x` faster** |
| Screenshot payload | `1,996 KB` (PNG) | `24 KB` (inline JPEG) | **`79.9x` smaller** |
| UI elements returned | `0` (without Helper APK) | `20` | Built in |
| `tap(540, 1100)` / `press_key(BACK)` | N/A | `115.5 ms` / `10.6 ms` | Direct control socket |

See [integrations/artemis/README.md](../integrations/artemis/README.md) for setup instructions.
