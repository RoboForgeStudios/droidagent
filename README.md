# droidagent

**Lightweight, cross-platform AI agent runtime, semantic MCP server, and live Web Mirror for real Android devices & emulators.**

**No `scrcpy` fork. No helper APK. No root. No MSYS2/SDL3/FFmpeg. Zero pip dependencies.**

* On-device server JAR: **`19 KB`** (compiled in ~2 s with `javac` + `d8`, launched via `app_process` over `LocalServerSocket` + `adb forward` — nothing left installed on the phone).
* Host runtime: **Pure Python 3.10+ stdlib** (works on Windows, macOS, and Linux).
* Built-in **Live Web Mirror & Agent HUD** (`http://127.0.0.1:8765`) with Ghost Cursor, toggleable UI/Compose `testTag` bounding boxes, click-to-control, and one-click Pause/Resume.
* Optional native 120 FPS mirror via untouched official [`scrcpy`](https://github.com/Genymobile/scrcpy) (`--backend scrcpy`).

---

## Why `droidagent` v2?

| Pain Point | Stock `adb` | `scrcpy` fork (v1) | **`droidagent` v2** |
|---|---|---|---|
| **Codebase / repo size** | Built-in | Full `scrcpy` fork (3,340+ commits, 57 MB ZIP) | **Standalone tiny repo (`19 KB` server JAR)** |
| **OS support** | Win / macOS / Linux | Prebuilt Win x64 only (MSYS2 build) | **Win / macOS / Linux (zero native C deps)** |
| **Full step (frame + UI tree)** | `~3,447 ms` (`2.24 MB` PNG) | `~10 ms` (H.264 stream) | **`~120 ms`** (`51 KB` inline JPEG) |
| **Warm UI tree** | `~2,210 ms` | `~2.5 ms` | **`~10.9 ms`** (98 nodes, live S23) |
| **Virtual display `ui.dump`** | Unscoped | Unscoped | **Filtered by `displayId` (`getWindowsOnAllDisplays`)** |
| **MCP screenshots** | Manual file | Local `screenshot_path` | **Inline base64 `image` block** |
| **Agent actions** | Raw pixel coords | Raw pixel coords | **Semantic (`tap_element`, `type_into`, `wait_for`, `handle_dialog`)** |
| **Jetpack Compose DX** | None | Note in README | **Built-in `compose_audit` + Web HUD hint** |
| **Live Mirror + Ghost Cursor** | None | Native SDL3 window | **Built-in Web Mirror** (+ optional official `scrcpy`) |

---

## Real Benchmarks (Samsung Galaxy S23, Android 17 / API 37, USB)

Measured live against a real feed screen (`98` UI nodes, `1080×2340`):

| Operation | Stock `adb` | **`droidagent` v2** |
|---|---:|---:|
| **UI tree (warm, 98 nodes)** | `2,210.0 ms` | **`10.88 ms`** (**203× faster**) |
| **Screenshot (960px JPEG q=75)** | `1,236.9 ms` (`2,244 KB` PNG) | **`94.54 ms`** (`51.6 KB` JPEG) |
| **Combined `observe` (frame + UI)** | `~3,447 ms` | **`120.19 ms`** (**28.7× faster**) |
| **Server binary pushed to device** | — | **`19,294 bytes`** |

> If you specifically need sub-10 ms hardware-decoded H.264 frame streaming or 30 s RAM video clips on Windows, see our experimental [`scrcpy-agent`](https://github.com/RoboForgeStudios/scrcpy) fork. For day-to-day AI app testing across Windows, macOS, and Linux, `droidagent` v2 is far simpler to install, maintain, and integrate.

---

## Quick Start (1 Minute)

```bash
# Optional: install editable CLI (`droidagent`)
pip install -e .

# Check Python, adb, connected devices & server JAR
python -m droidagent.cli doctor

# Rebuild the 19 KB server JAR anytime (requires JDK 17+ & Android SDK)
python server/build.py
```

### 1. Live Web Mirror & Agent HUD (Cross-Platform)
```bash
python -m droidagent.cli mirror
# Opens http://127.0.0.1:8765 in your browser:
#   - Live phone stream with click/swipe control
#   - Ghost Cursor (cyan = agent, amber = human)
#   - Toggleable UI / Compose testTag bounding boxes
#   - One-click Pause / Resume Agent + Allow Dialog
```
Want native 120 FPS mirroring instead? Run with the official untouched `scrcpy`:
```bash
python -m droidagent.cli mirror --backend scrcpy
```

### 2. Connect to Claude Code / Cursor / Codex / Antigravity (MCP)
```json
{
  "mcpServers": {
    "droidagent": {
      "command": "python",
      "args": ["-m", "droidagent.mcp_server"],
      "env": {
        "PYTHONPATH": "<path-to-droidagent>",
        "DROIDAGENT_DENY_PACKAGES": "com.bank.*,com.android.vending"
      }
    }
  }
}
```
Optional env vars: `DROIDAGENT_SERIAL`, `DROIDAGENT_DISPLAY_ID`, `DROIDAGENT_POLICY` (TOML path), `DROIDAGENT_WEB_MIRROR=1`, `DROIDAGENT_MIRROR_PORT=8765`, `DROIDAGENT_MAX_RPM`.

### 3. MCP Tools Exposed (16)
* **Semantic (preferred):** `android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog`, `android_assert_state`, `android_compose_audit`
* **Observe & mirror:** `android_observe` *(returns inline JPEG + UI tree)*, `android_open_mirror` (`web` or `scrcpy`), `android_list_devices`
* **Low-level & safety:** `android_tap`, `android_swipe`, `android_type`, `android_key`, `android_launch_app`, `android_pause`, `android_resume`

---

## Jetpack Compose Tip
To expose stable selectors to any Android AI agent (including `droidagent`), enable `testTagsAsResourceId` on your root composable (and inside `Dialog` / `ModalBottomSheet`):

```kotlin
Modifier.semantics {
    testTagsAsResourceId = true
}
// On interactive elements:
Modifier.testTag("login_button")
```
Run `android_compose_audit` (or glance at the banner in the Web Mirror) to verify whether a screen exposes resource IDs cleanly.

---

## Architecture
```text
droidagent/
├── server/src/dev/droidagent/   # 5 tiny Java files -> 19 KB droidagent-server.jar
│   ├── Main.java                # Abstract LocalServerSocket (never exposed on network)
│   ├── UiEngine.java            # Lazy warm UiAutomation + displayId filtering + semantic find
│   ├── InputEngine.java         # InputManagerGlobal/InputManager + displayId routing
│   ├── ScreenEngine.java        # In-process takeScreenshot + resize + JPEG + luma diff
│   └── JsonUtil.java            # Zero-dep JSON parser/serializer
└── droidagent/                  # Zero-dep Python 3.10+ package
    ├── adb_transport.py         # Auto-discovers adb, emulators/USB/Wi-Fi, official scrcpy
    ├── client.py                # Thread-safe SDK + semantic API + event hub
    ├── policy.py                # allow/deny/confirm wildcard rules + rate limit
    ├── web_mirror.py            # Zero-dep HTTP MJPEG + API server
    ├── mirror_ui.html           # Single-file dark-mode Web Mirror & Ghost Cursor UI
    ├── mcp_server.py            # Stdio MCP server with inline base64 JPEG images
    └── cli.py                   # `doctor`, `devices`, `mirror`, `mcp`, `build-server`
```

## License
Apache-2.0
