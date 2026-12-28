<div align="center">

# droidagent

**Native GPU Android mirror, engineering Inspector, direct media/clipboard handoff, and a 32-tool MCP server in one Rust executable (`~9.2 MB`, 0 external DLLs).**

[![Release](https://img.shields.io/github/v/release/RoboForgeStudios/droidagent?style=flat-square&color=22d3ee)](https://github.com/RoboForgeStudios/droidagent/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-34d399?style=flat-square)](LICENSE)
[![OS](https://img.shields.io/badge/OS-Windows%20%7C%20macOS%20%7C%20Linux-a78bfa?style=flat-square)](#cross-platform-support)
[![Zero DLLs](https://img.shields.io/badge/external%20DLLs-0-10b981?style=flat-square)](#benchmarks)

**No `scrcpy` fork. No FFmpeg or SDL DLLs. No Python. No browser required. No helper APK. No root.**

<br/>

<img src="docs/images/hero-studio.png" alt="droidagent Floating Phone Silhouette and Engineering Inspector" width="760"/>

</div>

---

## Why `droidagent`?

When you build Android apps or games with **Claude Code, Codex, Cursor, or Antigravity** and ask them to check your app, standard tooling slows down the loop:
* `adb screencap` + `uiautomator dump` takes **~3.4 seconds per step** and provides no performance or logcat context.
* A single screenshot hides **jank, dropped frames, memory spikes, crashes, contrast issues, and motion bugs**.
* Moving test videos and UTF-8 captions from PC to phone often falls back to messaging apps like Telegram Saved Messages.

`droidagent` v1.2.1 replaces that stack with a native Rust executable (embedding a 26 KB on-device DEX server built from `server/src/`):
1. **Native GPU Phone Mirror:** transparent floating Phone Silhouette (`Alt+B`) with SDF rounded OLED corners, clickable side hardware buttons (`Vol+`, `Vol-`, `Power`), auto-fit to monitor work area, and Windows taskbar pinning (launch with no arguments; embedded PE icon). Runs at **`~2.6%` CPU on live 1080x2340 video (`0.48%` idle)** via hardware D3D11 NVDEC + `WGL_NV_DX_interop2`.
2. **Engineering `Inspector` (`Tab`):** neutral graphite panel with **`Copy Report`** (Markdown diagnostic packet + PNG path), **`Capture 2x2`** (timestamped 4-frame contact sheet), and three tabs (`Vitals`, `Audit`, `Logs`). Includes Z-order modal dialog filtering, R8/release Compose detection, WCAG contrast checks, and Android 17 logcat noise deduplication.
3. **Direct Drag-and-Drop Media & UTF-8 Clipboard:** drag videos/images onto the mirror window (blue drop overlay + byte-accurate progress toast) to save straight to `/sdcard/DCIM/droidagent/` and refresh Gallery. Use the **`Clip`** button or `android_send_post` / `android_set_clipboard` to push Cyrillic, emoji, and multiline captions directly to the Android clipboard.
4. **32-Tool Native Rust MCP Server (`droidagent mcp`):** zero Python required, auto-reconnect on dropped sockets, stdio isolation, and a drop-in Google ARTEMIS driver (`83x` faster `get_screen_data()`).

---

## Benchmarks

Measured live on **Samsung Galaxy S23 (`1080x2340`, USB, Windows 11 + RTX 2060)**:

| Metric | Stock `adb` | `scrcpy` (FFmpeg + SDL2) | `droidagent` v1.2 |
| --- | ---: | ---: | ---: |
| **Distribution** | CLI only | Exe + 12+ external DLLs | **`~9.2 MB` exe (`0` external DLLs)** |
| **Live 1080x2340 Video CPU** | N/A | `5.0%` CPU | **`2.6%` CPU** (Zero-Copy GPU NVDEC) |
| **Static Screen CPU** | N/A | `~2-3%` CPU | **`0.48%` CPU** |
| **Clipboard Screenshot (`Ctrl+S`)** | Manual `screencap` | OS snipping tool | **`7.0 ms` direct to clipboard** |
| **Warm UI Tree (`ui.dump`)** | `2,210 ms` | N/A | **`4.5 ms`** (~490x faster) |
| **Inline JPEG from Live H.264** | `1,237 ms` (`2.2 MB` PNG) | N/A | **`10-18 ms`** (`~24-65 KB` JPEG) |
| **Save Last 30s H.264 Clip** | `scrcpy --record` | Disk file | **`0.17 ms`** (from RAM ring buffer) |
| **Google ARTEMIS `get_screen_data()`** | `1,547.8 ms` (`1,996 KB` PNG) | N/A | **`18.6 ms` (`24 KB` JPEG, `83.1x` faster)** |

---

## Quick Start

Only `adb` (from Android platform-tools) is needed at runtime.

### Build from Source (Recommended for Auditing)

The 26 KB on-device DEX server (`assets/droidagent-server.jar`, built from `server/src/` with `server/build.py`) is committed in the repo, so you only need Rust to compile the desktop executable:

```bash
# Build native release executable (Windows / macOS / Linux)
cargo build --release

# (Optional) Rebuild assets/droidagent-server.jar from source (JDK + Android SDK d8, ~2s, no Gradle)
python server/build.py
```

On Linux, install windowing/clipboard dev packages first:
```bash
sudo apt install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libssl-dev libgtk-3-dev libgl1-mesa-dev
```

### Prebuilt Releases

Standalone executables for Windows x64, macOS (arm64/x64), and Linux x64 are also published on [GitHub Releases](https://github.com/RoboForgeStudios/droidagent/releases).

### Run

```bash
# Launch the native GPU mirror directly (same as double-clicking or taskbar pin)
droidagent

# Check adb, connected devices, and embedded DEX server
droidagent doctor

# Optional WebCodecs mirror for remote SSH / CI sessions
droidagent mirror --web

# Run live latency and H.264 stream benchmark
droidagent bench
```

### Connect to Claude Code / Cursor / Antigravity / Codex (MCP)

Add `droidagent` to your IDE's MCP configuration:

```json
{
  "mcpServers": {
    "droidagent": {
      "command": "/path/to/droidagent",
      "args": ["mcp"],
      "env": {
        "DROIDAGENT_DENY_PACKAGES": "com.bank.*,com.android.vending"
      }
    }
  }
}
```

> **Package Guardrails:** `DROIDAGENT_DENY_PACKAGES` is a blocklist. All other installed apps remain accessible unless you add an allowlist. To restrict the AI strictly to your own projects, add these optional keys to `"env"` (or pass `"DROIDAGENT_POLICY": "/path/to/policy.toml"`):
> ```jsonc
> "DROIDAGENT_ALLOW_PACKAGES": "com.yourcompany.*,com.example.myapp",
> "DROIDAGENT_MAX_RPM": "60"
> ```

Then ask your assistant:
> *"Use `android_diagnose` to inspect my app on the connected phone and list bugs, jank, or UX issues to fix."*

---

## 32 Built-In MCP Tools

Full parameter reference, shortcuts, Drag-and-Drop details, Inspector behavior, CLI options, and example workflows are documented in **[docs/FEATURES.md](docs/FEATURES.md)**.

| Category | Count | Tools |
| --- | ---: | --- |
| **Diagnostics & Review** | 6 | `android_diagnose`, `android_motion_storyboard`, `android_perf_vitals`, `android_logcat`, `android_ux_audit`, `android_compose_audit` |
| **Perception & Evidence** | 4 | `android_observe`, `android_assert_state`, `android_wait_for_change`, `android_save_clip` |
| **Semantic Actions** | 4 | `android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog` |
| **Direct Input & Scrolling** | 6 | `android_tap`, `android_long_press`, `android_scroll`, `android_swipe`, `android_type`, `android_key` |
| **Media, Clipboard & Control** | 6 | `android_send_post`, `android_push_media`, `android_set_clipboard`, `android_wake_screen`, `android_list_apps`, `android_read_notifications` |
| **Apps, Mirror & Guardrails** | 6 | `android_launch_app`, `android_open_mirror`, `android_pause`, `android_resume`, `android_device_info`, `android_list_devices` |

---

## Architecture

```mermaid
flowchart LR
    subgraph Android["Android Device (Zero Root / Zero APK)"]
        DISP["DisplayManager VirtualDisplay"] --> MC["HW MediaCodec H.264<br/>Main L5.1 · 0 B-frames · 60 FPS"]
        UIA["Warm UiAutomation<br/>~4.5 ms · Z-order & displayId"]
        INP["InputManagerGlobal + IClipboard<br/>Touch / Scroll / Keys / UTF-8"]
    end

    MC -- "LocalServerSocket #1 (H.264)" --> HUB["Rust VideoHub<br/>30s RAM Ring + Motion 2x2"]
    UIA & INP <-- "LocalServerSocket #2 (NDJSON)" --> CTRL["Rust AgentRuntime<br/>Policy Guardrails + Diagnostics"]

    HUB --> DEC["Pluggable H264Decoder<br/>Win: D3D11 NVDEC + Zero-Copy VRAM<br/>macOS/Linux: OpenH264 + GL YUV Shader"]
    DEC --> UI["Native GPU Mirror<br/>Phone Silhouette + Inspector"]
    HUB & CTRL --> MCP["32-Tool Native MCP Server<br/>Claude / Cursor / Antigravity / Codex"]
```

---

## Cross-Platform Support

| OS | Native GPU Mirror & Inspector | MCP Server (32 Tools) | Video Decoder Pipeline |
| --- | --- | --- | --- |
| **Windows 10/11 (x64)** | Full support | Full support | Hardware D3D11 (NVDEC / QuickSync / VCN) + `WGL_NV_DX_interop2` (`0` DLLs, `~2.6%` CPU) + staging/SW fallback |
| **macOS (Apple Silicon & Intel)** | Full support | Full support | Built-in `OpenH264` + OpenGL I420 shader (`0` external deps) |
| **Linux (X11 / Wayland)** | Full support | Full support | Built-in `OpenH264` + OpenGL I420 shader (`0` external deps) |

Override decoder anytime with `DROIDAGENT_SW_DECODE=1` or `DROIDAGENT_NO_GPU_INTEROP=1`.

---

## Additional Docs & Integrations

* **[docs/FEATURES.md](docs/FEATURES.md):** Complete reference for the mirror, Inspector, shortcuts, Drag-and-Drop, `Clip` button, all 32 MCP tools, CLI flags, and env vars.
* **[integrations/artemis/README.md](integrations/artemis/README.md):** Drop-in Google ARTEMIS driver (`ARTEMIS_DRIVER=droidagent`) cutting `get_screen_data()` from `1,548 ms` to `18.6 ms` (`83.1x` faster) and screenshot size from `1,996 KB` PNG to `24 KB` JPEG.
* **[examples/policy.example.toml](examples/policy.example.toml):** Configure `allow_packages`, `deny_packages`, `confirm_packages`, and `max_actions_per_minute`.
* **[HANDOFF.md](HANDOFF.md) & [AGENTS.md](AGENTS.md):** Technical architecture, wire protocols, invariants, and extension cookbooks for contributors and AI coding agents.

## License

Apache-2.0. See [LICENSE](LICENSE).
