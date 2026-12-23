# droidagent

**Standalone `scrcpy`-level 60 FPS Android Mirror, AI Studio & Semantic MCP Runtime — compiled into a single `4.2 MB` native Rust binary.**

**No `scrcpy` fork. No helper APK. No root. No Python. No FFmpeg/SDL3 DLLs.**

* **On-device server (`23.7 KB` DEX embedded in the binary):** launched via `app_process` over dual abstract `LocalServerSocket`s — hardware `MediaCodec` H.264 directly from `DisplayManager` `VirtualDisplay` (zero-copy `Surface`, exact native `1080×2340`, 60 FPS, dynamic rotation restart) + lazy warm `UiAutomation` (`displayId`-isolated via `getWindowsOnAllDisplays`) + `InputManagerGlobal` live touch/scroll/key injection.
* **Premium Mirror & AI Studio (`droidagent mirror`):** launches a sleek chromeless desktop window powered by **GPU WebCodecs `VideoDecoder`** (`hardwareAcceleration: 'prefer-hardware'`, `optimizeForLatency: true`) — razor-sharp `1080×2340`, zero black bars, live mouse drag/swipe, right-click = Back, middle-click = Home, mouse wheel scroll, keyboard forwarding, plus a collapsible **AI Studio Drawer** (`Tab`): 60 FPS Ghost Cursor, **UI X-Ray & Compose `testTag` Hover Inspector**, Human Takeover (`Pause`/`Resume`), and 1-click **30s H.264 clip export** from RAM.
* **Native Rust MCP Server (`droidagent mcp` — 18 tools):** zero Python required. Decodes live H.264 frames in-process via OpenH264 (`~14 ms` full-res JPEG) and returns **inline base64 JPEG (`type: "image"`)** + warm `~4 ms` UI tree, semantic actions (`android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog`, `android_compose_audit`), `policy.toml` guardrails, and `android_open_mirror` to pop open the live 60 FPS window attached to the active MCP session.

---

## Real Benchmarks (Samsung Galaxy S23, Android 17 / API 37, USB)

Measured live on a real `1080×2340` screen (`96` UI nodes) via `droidagent bench`:

| Metric | Stock `adb` | **`droidagent` 2.0** | Difference |
|---|---:|---:|---:|
| **Distribution** | CLI only | **Single `4.22 MB` binary** (`0` DLLs, `0` Python) | Self-contained |
| **Live Mirror** | None | **GPU WebCodecs H.264 (`1080×2340`, 60 FPS)** | Razor-sharp, zero bars |
| **Warm UI tree (96 nodes)** | `2,210.0 ms` | **`3.99 ms`** | **554× faster** |
| **Full-res JPEG from live H.264** | `1,236.9 ms` (`2.24 MB` PNG) | **`14.06 ms`** (`61.5 KB` JPEG) | **88× faster, 36× smaller** |
| **Save last 30s H.264 clip** | `scrcpy --record` + `ffmpeg` | **`0.40 ms`** (`374 KB` from RAM) | **Instant** |
| **MCP `android_observe`** | Manual file | **Inline `image` block + UI tree** | Ready for any MCP IDE |

---

## Quick Start

```bash
# 1. Check adb, connected devices & embedded 23 KB server JAR
droidagent doctor

# 2. Launch the chromeless 60 FPS desktop mirror (+ press Tab for AI Studio)
droidagent mirror

# 3. Run live latency & H.264 stream benchmark
droidagent bench

# 4. List USB / Wi-Fi devices & emulators
droidagent devices
```

### Mirror Controls & Shortcuts
* **Left-click & drag:** live multi-point touch / smooth 60 FPS scrolling
* **Right-click:** Android Back
* **Middle-click:** Android Home
* **Mouse wheel:** native `ACTION_SCROLL`
* **Keyboard:** direct typing, `Enter`, `Backspace`, `Esc` (Back)
* **`Tab`:** toggle collapsible AI Studio Drawer
* **`UI X-Ray` + `Alt+Click`:** inspect any UI node / Compose `testTag` live over the 60 FPS stream and copy its MCP selector

---

## Connect to AI IDEs (MCP — Zero Python)

Add `droidagent` directly to **Claude Code**, **Cursor**, **Codex**, or **Antigravity**:

```json
{
  "mcpServers": {
    "droidagent": {
      "command": "<path-to>/droidagent.exe",
      "args": ["mcp"],
      "env": {
        "DROIDAGENT_DENY_PACKAGES": "com.bank.*,com.android.vending"
      }
    }
  }
}
```

Optional env vars: `DROIDAGENT_SERIAL`, `DROIDAGENT_DISPLAY_ID`, `DROIDAGENT_POLICY` (TOML path), `DROIDAGENT_ALLOW_PACKAGES`, `DROIDAGENT_CONFIRM_PACKAGES`, `DROIDAGENT_MAX_RPM`.

### MCP Tools Exposed (18)
* **Semantic (preferred):** `android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog`, `android_assert_state`, `android_compose_audit`
* **Observe, Mirror & Clips:** `android_observe` *(inline JPEG + warm UI tree)*, `android_open_mirror`, `android_save_clip`, `android_device_info`, `android_list_devices`
* **Low-level & Safety:** `android_tap` *(with `expect_frame_id` `STALE_SCREEN` guard)*, `android_swipe`, `android_type`, `android_key`, `android_launch_app`, `android_pause`, `android_resume`

---

## Build from Source

Requires Rust (`cargo`), JDK 17+, and Android SDK (`platforms` + `build-tools`).

```bash
# 1. Compile the 23 KB on-device H.264 + UiAutomation DEX (javac + d8, ~2s, no Gradle!)
python server/build.py

# 2. Build the single self-contained native binary (embeds server JAR + UI)
cargo build --release
# Output: target/release/droidagent.exe (~4.2 MB)
```

## Architecture
```text
droidagent/
├── server/src/dev/droidagent/   # 6 Java files -> 23.7 KB embedded DEX (no Gradle)
│   ├── DisplayUtil.java         # DisplayManager VirtualDisplay mirror + SurfaceControl fallback + rotation
│   ├── VideoStreamer.java       # Hardware MediaCodec H.264 (60 FPS, low-latency Annex-B, auto-align)
│   ├── UiEngine.java            # Lazy warm UiAutomation + displayId filtering + semantic find/dialog/Compose
│   ├── InputEngine.java         # InputManagerGlobal live touch/scroll/key injection
│   ├── JsonUtil.java            # Zero-dep JSON parser/serializer
│   └── Main.java                # Dual LocalServerSocket (video + ctrl)
├── src/                         # Native Rust core (~4.2 MB static release binary)
│   ├── adb.rs                   # Cross-platform adb discovery, embedded JAR push, dual forward
│   ├── video.rs                 # Zero-copy H.264 WebSocket fanout, 30s RAM ring buffer, OpenH264+JPEG+diff
│   ├── control.rs               # Async NDJSON RPC, live touch/scroll, timeline & Human Takeover
│   ├── policy.rs                # policy.toml allow/deny/confirm wildcards & rate limit
│   ├── web.rs                   # Axum HTTP + /ws/video + /ws/ctrl + chromeless desktop app launcher
│   ├── mcp.rs                   # Native stdio MCP server (18 tools, inline JPEG)
│   └── main.rs                  # CLI: mirror, mcp, devices, doctor, bench
└── ui/index.html                # Embedded GPU WebCodecs H.264 mirror + collapsible AI Studio UI
```

## License
Apache-2.0
