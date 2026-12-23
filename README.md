<div align="center">

# droidagent

**Zero-DLL Native GPU Android Mirror, Floating Phone Silhouette, Pro AI Studio & 23-Tool Semantic MCP Server — in one single `9.2 MB` Rust binary.**

[![Release](https://img.shields.io/github/v/release/RoboForgeStudios/droidagent?style=flat-square&color=22d3ee)](https://github.com/RoboForgeStudios/droidagent/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-34d399?style=flat-square)](LICENSE)
[![OS](https://img.shields.io/badge/OS-Windows%20%7C%20macOS%20%7C%20Linux-a78bfa?style=flat-square)](#cross-platform-support)
[![Zero DLLs](https://img.shields.io/badge/external%20DLLs-0-10b981?style=flat-square)](#benchmarks)

**No `scrcpy` fork. No FFmpeg/SDL DLLs. No Python. No browser needed. No helper APK. No root.**

<br/>

<img src="docs/images/hero-studio.png" alt="droidagent Floating Phone Silhouette and AI Studio" width="760"/>

</div>

---

## Why `droidagent`?

When you build Android apps or games with **Claude Code, Codex, Cursor, or Antigravity** and say *"check my app/game and tell me what to fix & improve"*, standard tools leave your AI half-blind:
* `adb screencap` + `uiautomator dump` takes **~3.4 seconds per step** and returns no performance or error context.
* A single static screenshot hides **jank, frame drops, memory leaks, logcat exceptions, tiny touch targets, and game motion**.

**`droidagent`** replaces that entire stack with **one standalone native executable** (`~9.2 MB` with an embedded `23.8 KB` on-device DEX server):
1. **Floating Zero-Copy GPU Phone Mirror:** true per-pixel transparent **Phone Silhouette** with SDF anti-aliased rounded OLED corners, clickable side hardware buttons (`Vol+`, `Vol-`, `Power`), and a smoked-glass floating toolbar — running at **`2.6%` CPU on live 1080×2340 video (`0.48%` idle)** via hardware D3D11 NVDEC + `WGL_NV_DX_interop2`.
2. **Pro AI Studio (`Tab`):** live FPS sparkline, `gfxinfo` Jank% & `p95/p99` frame times, `meminfo` PSS/Graphics RAM, PID-filtered `logcat`, interactive **UI X-Ray** (`Alt+X`), **Game Coordinate Grid** (`Alt+G`), **1-click `Copy AI Review`** (copies full Markdown diagnostic packet + PNG path for `Ctrl+V` into any chat), and **1-click `Motion 2×2`** timestamped storyboard.
3. **23-Tool Native Rust MCP Server (`droidagent mcp`):** zero Python required. Flagship **`android_diagnose`** returns the complete picture (perf vitals + logcat + deterministic UX/WCAG audit + inline JPEG with auto coordinate grid in Game mode + optional 2×2 Motion Storyboard) in **one tool call**.

---

## Benchmarks

Measured live on **Samsung Galaxy S23 (`1080×2340`, USB, Windows 11 + RTX 2060)**:

| Metric | Stock `adb` | `scrcpy` (FFmpeg + SDL2) | **`droidagent` v1.0** |
|---|---:|---:|---:|
| **Distribution** | CLI only | Exe + 12+ external DLLs | **Single `9.2 MB` binary (`0` external DLLs)** |
| **Live 1080×2340 Video CPU** | N/A | `5.0%` CPU | **`2.6%` CPU** (Zero-Copy GPU NVDEC) |
| **Static Screen CPU** | N/A | `~2–3%` CPU | **`0.48%` CPU** |
| **1-Click Clipboard Screenshot (`Ctrl+S`)** | Manual `screencap` | OS snipping tool | **`7.0 ms` direct to clipboard** |
| **Warm UI Tree (`ui.dump`)** | `2,210 ms` | N/A | **`4.5 ms`** (~490× faster) |
| **Inline JPEG from Live H.264** | `1,237 ms` (`2.2 MB` PNG) | N/A | **`10–15 ms`** (`~65 KB` JPEG) |
| **Save Last 30s H.264 Clip** | `scrcpy --record` | Disk file | **`0.17 ms`** (from RAM ring buffer) |

---

## Quick Start (30 Seconds)

### 1. Download a Prebuilt Single Binary
Grab the standalone binary for your OS from [**GitHub Releases**](https://github.com/RoboForgeStudios/droidagent/releases) (`0` dependencies beyond `adb` from Android platform-tools).

### 2. Run
```bash
# Check adb & connected USB / Wi-Fi devices
droidagent doctor

# Open the floating GPU Phone Silhouette & AI Studio (press Tab for Studio)
droidagent mirror

# Optional web mirror for remote SSH / CI sessions
droidagent mirror --web

# Run live latency & H.264 stream benchmark
droidagent bench
```

### 3. Connect to Claude Code / Cursor / Antigravity / Codex (MCP — Zero Python)

Add `droidagent` to your IDE's MCP config:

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

> **Package Guardrails (Transparent by Default):**
> `DROIDAGENT_DENY_PACKAGES` is a blocklist — all other installed apps remain accessible unless you add an allowlist. To **strictly restrict the AI to only your own apps**, add these keys to `"env"` (or pass `"DROIDAGENT_POLICY": "/path/to/policy.toml"`):
> ```jsonc
> // Optional strict allowlist & rate limit inside "env":
> "DROIDAGENT_ALLOW_PACKAGES": "com.yourcompany.*,com.example.myapp",
> "DROIDAGENT_MAX_RPM": "60"
> ```

Then ask your AI assistant:
> *"Use `android_diagnose` to inspect my app/game on the connected phone and tell me what bugs, jank, or UX issues we should fix."*

---

## Mirror & Studio Shortcuts

| Shortcut | Action |
|---|---|
| **Left-click & drag** | Live 60 FPS multi-point touch & smooth scrolling |
| **Right-click / Middle-click** | Android Back / Home |
| **Scroll wheel** | Native `ACTION_SCROLL` |
| **`Ctrl+S`** (or Camera icon) | Copy crisp full-res screenshot straight to OS clipboard (`Ctrl+V` into chats) |
| **`Ctrl+V`** | Paste clipboard text directly into phone |
| **`Tab`** | Toggle floating **droidagent Studio** (`Vitals` · `Inspect` · `Live`) |
| **`Alt+B`** | Toggle floating **Phone Silhouette** vs borderless screen |
| **`Alt+T`** | Pin window **Always on Top** over your IDE |
| **`Alt+X`** | Toggle **UI X-Ray** (`Alt+Click` copies MCP selector) |
| **`Alt+G`** | Toggle **Game Coordinate Grid** (`A1..D8` pixel coordinates) |
| **`Alt+P`** | Pause / Resume AI Agent (**Human Takeover**) |
| **`F11` / `Alt+Enter`** | Native Fullscreen (`Esc` exits) |

---

## 23 Built-In MCP Tools

| Category | Tools |
|---|---|
| **Full-Picture AI Review & Games** | `android_diagnose` *(1-call Vitals + Logcat + UX/WCAG Audit + Grid JPEG + Motion 2×2)*, `android_motion_storyboard`, `android_perf_vitals`, `android_logcat`, `android_ux_audit`, `android_compose_audit` |
| **Fast Perception** | `android_observe` *(inline JPEG + warm `displayId`-isolated UI tree + optional coord grid)*, `android_assert_state`, `android_save_clip` *(last 30s H.264 from RAM in <1ms)* |
| **Semantic Actions** | `android_tap_element` *(by `rid`/`testTag`, `text`, `desc`, `cls`)*, `android_type_into`, `android_wait_for`, `android_handle_dialog` *(EN/RU permission dialogs)* |
| **Low-Level Input & Apps** | `android_tap` *(with `expect_frame_id` stale-screen guard)*, `android_swipe`, `android_type`, `android_key`, `android_launch_app` *(enforced by `policy.toml`)* |
| **Session & Guardrails** | `android_open_mirror`, `android_pause`, `android_resume`, `android_device_info`, `android_list_devices` |

---

## Architecture

```mermaid
flowchart LR
    subgraph Android["Android Device (Zero Root / Zero APK)"]
        DISP["DisplayManager VirtualDisplay"] --> MC["HW MediaCodec H.264<br/>Main L5.1 · 0 B-frames · 60 FPS"]
        UIA["Warm UiAutomation<br/>~4.5 ms · displayId-isolated"]
        INP["InputManagerGlobal<br/>Touch / Scroll / Keys"]
    end

    MC -- "LocalServerSocket #1 (H.264)" --> HUB["Rust VideoHub<br/>30s RAM Ring + Motion 2x2"]
    UIA & INP <-- "LocalServerSocket #2 (NDJSON)" --> CTRL["Rust AgentRuntime<br/>Policy Guardrails + Diagnostics"]

    HUB --> DEC["Pluggable H264Decoder<br/>Win: D3D11 NVDEC + Zero-Copy VRAM<br/>macOS/Linux: OpenH264 + GL YUV Shader"]
    DEC --> UI["Floating Native GPU Mirror<br/>Phone Silhouette + AI Studio"]
    HUB & CTRL --> MCP["23-Tool Native MCP Server<br/>Claude / Cursor / Antigravity / Codex"]
```

---

## Cross-Platform Support

| OS | Native Floating Mirror & Studio | MCP Server (23 Tools) | Video Decoder Pipeline |
|---|---|---|---|
| **Windows 10/11 (x64)** | Full support | Full support | **Zero-Copy Hardware D3D11 (NVDEC / QuickSync / VCN) + `WGL_NV_DX_interop2`** (`0` DLLs, `~2.6%` CPU) + automatic staging/SW fallback |
| **macOS (Apple Silicon & Intel)** | Full support | Full support | Built-in `OpenH264` + GPU OpenGL I420 shader (`0` external deps) |
| **Linux (X11 / Wayland)** | Full support | Full support | Built-in `OpenH264` + GPU OpenGL I420 shader (`0` external deps) |

> Override decoder anytime with `DROIDAGENT_SW_DECODE=1` or `DROIDAGENT_NO_GPU_INTEROP=1`.

---

## Build from Source

The `23.8 KB` on-device server DEX (`assets/droidagent-server.jar`) is prebuilt in the repo, so you **only need Rust** to build the desktop binary:

```bash
# Build single native release binary (Windows / macOS / Linux)
cargo build --release

# (Optional) Rebuild the embedded 23.8 KB Android DEX server (requires JDK + Android SDK d8, ~2s, no Gradle)
python server/build.py
```

On Linux, install GUI/clipboard dev libraries first:
```bash
sudo apt install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libssl-dev libgtk-3-dev libgl1-mesa-dev
```

## Guardrails (`policy.toml`)

See [examples/policy.example.toml](examples/policy.example.toml) to configure `allow_packages`, `deny_packages` (e.g. banking apps), `confirm_packages`, and `max_actions_per_minute`.

## Accelerate Google ARTEMIS (`83×` Faster)

Using **Google ARTEMIS**? Drop in [`integrations/artemis/droidagent_driver.py`](integrations/artemis/droidagent_driver.py) and set `ARTEMIS_DRIVER=droidagent` to cut ARTEMIS's `get_screen_data()` from `~1,548 ms` (`~2 MB` PNG) down to **`18.6 ms`** (`~24 KB` inline JPEG) with warm Z-order UI trees out of the box — see [**integrations/artemis/README.md**](integrations/artemis/README.md) for the 2-minute setup & benchmarks.

## For Contributors, Forkers & AI Coding Agents

Want to fork `droidagent`, add a native macOS VideoToolbox / Linux VA-API hardware decoder, add new MCP tools, or hand the repo to an AI coding agent?

* **[HANDOFF.md](HANDOFF.md)** — Complete technical architecture, binary & NDJSON wire protocols, zero-copy GPU pipeline internals, battle-tested invariants/gotchas, and step-by-step extension cookbooks.
* **[AGENTS.md](AGENTS.md)** — Compact machine-focused quickstart & safety checklist automatically picked up by Claude Code, Codex, Cursor, and Antigravity.

## License

Apache-2.0 — see [LICENSE](LICENSE).
