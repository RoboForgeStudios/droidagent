# `droidagent`: Technical Handoff & Architecture Guide

> **Audience:** AI coding agents (Claude Code, Codex, Cursor, Antigravity) and engineers forking, auditing, or extending `droidagent`.
> **Version:** `1.2.1` · **License:** Apache-2.0 · **Repository:** `RoboForgeStudios/droidagent`
> **User & tool reference:** See [docs/FEATURES.md](docs/FEATURES.md). **Quick agent guardrails:** See [AGENTS.md](AGENTS.md).

---

## 1. Product Vision & Core Architectural Pillars

`droidagent` is a **standalone native Rust executable (`~9.2 MB`)** that turns any connected Android device or emulator (USB or Wi-Fi ADB, **zero root, zero helper APK**) into:

1. **A zero-copy hardware GPU desktop mirror** with a floating per-pixel transparent **Phone Silhouette**, taskbar-pinnable no-arg launch with embedded PE icon, and Drag-and-Drop media transfer (`~2.6%` CPU on live `1080x2340` video, `~0.48%` idle).
2. **An engineering Inspector (`Tab`)** giving developers and LLMs real-time performance telemetry (`gfxinfo`, `meminfo`, thermal), PID-filtered `logcat`, deterministic Z-order UX/WCAG auditing, UI Bounds, Game Coord Grid, `Copy Report`, `Capture 2x2`, and a UTF-8 `Clip` clipboard dock.
3. **A native 32-tool stdio MCP server (`droidagent mcp`)** for AI coding assistants, replacing slow ~3.4s `adb screencap` + `uiautomator dump` loops with ~4.5 ms warm UI trees, ~10-18 ms inline JPEGs from live H.264, `android_diagnose`, and `android_send_post`.

### Non-Negotiable Design Constraints

Preserve these invariants across all forks and PRs:

| Pillar | Constraint | Why |
|---|---|---|
| **Zero external DLLs** | Never depend on FFmpeg, SDL2, Python, or Node at runtime. | Only `adb` is external. |
| **Embedded on-device server** | `assets/droidagent-server.jar` (`~26 KB` DEX) is compiled into the binary via `include_bytes!`. | Zero helper APK installation, zero version mismatch between host and device. |
| **Zero-copy GPU hot path** | Normal mirroring must NEVER read decoded frames back to CPU RAM on supported GPUs. | Keeps CPU below `scrcpy` (`~2.6%` active / `0.48%` idle). Readback runs **only** on demand (`Ctrl+S`, MCP capture, Motion 2×2). |
| **Event-driven UI idle** | Never call `ctx.request_repaint()` unconditionally in `eframe::App::update`. | Repaint only on new video frames (`repaint_cb`), user interaction, or timed Studio polls. |
| **Cross-platform parity** | Windows, macOS (arm64/x64), and Linux (X11/Wayland) must compile cleanly from one codebase. | Hardware decoders are behind `#[cfg(...)]` implementing `H264Decoder`; `OpenH264` is the universal fallback. |

---

## 2. Complete Repository Map

### Host Application (Rust — `src/`)

| File | Responsibility | Key Symbols |
|---|---|---|
| `src/main.rs` | CLI entrypoint (`clap`), 2-worker Tokio runtime, subcommand dispatch (`mirror`, `mcp`, `devices`, `doctor`, `bench`). | `Cli`, `Commands`, `main` |
| `src/adb.rs` | `adb` discovery, device listing, stale server cleanup (`pkill`), pushing embedded DEX, launching `app_process`, waiting for `DROIDAGENT_READY`, setting up `adb forward` for both sockets, and tearing down on `Drop`. | `SERVER_JAR_BYTES`, `find_adb`, `list_devices`, `ServerSession` |
| `src/control.rs` | Async control-socket NDJSON client, `Policy` enforcement, human pause/takeover gate, HUD event ring (`broadcast`), fire-and-forget live touch/scroll, high-level actions, and `diagnose()`. | `AgentRuntime`, `HudEvent`, `rpc`, `touch_live`, `scroll_live`, `diagnose` |
| `src/video.rs` | Video-socket binary demuxer, 30s / 8 MB RAM H.264 ring buffer, dedicated decode thread with backlog drop-to-keyframe, JPEG/RGBA on-demand snapshots, `A1..D8` Game Coordinate Grid renderer, and 2×2 Motion Storyboard compositor with built-in 5×7 pixel font. | `VideoHub`, `VideoMeta`, `grab_rgba_snapshot`, `grab_jpeg_with_grid`, `capture_motion_storyboard_jpeg`, `export_clip_h264` |
| `src/decoder/mod.rs` | Pluggable `H264Decoder` trait, `PixelLayout` (`GpuShared`, `Nv12`, `I420`), `DecodedFrame`, and runtime decoder selector (`create_best_decoder`). | `H264Decoder`, `PixelLayout`, `DecodedFrame`, `create_best_decoder` |
| `src/decoder/mf_win.rs` | *(Windows only)* Direct3D 11 + Media Foundation hardware H.264 decoder (`CLSID_MSH264DecoderMFT` -> DXVA/NVDEC -> `ID3D11VideoProcessor` `NV12 -> RGBA8` + aperture crop) with automatic staging fallback. | `MfD3d11Decoder` |
| `src/decoder/d3d11_share.rs` | *(Windows only)* Shared VRAM `vp_tex` / `rgba_tex` pair for `WGL_NV_DX_interop2` and on-demand staging `readback_rgba()`. | `GpuSharedFrame` |
| `src/decoder/openh264_sw.rs` | Cross-platform zero-dep software H.264 decoder (`openh264 0.9`) producing planar `I420` frames (used on macOS, Linux, and `DROIDAGENT_SW_DECODE=1`). | `OpenH264Decoder` |
| `src/yuv_gl.rs` | OpenGL 3.3 Core renderer inside `eframe`/`glow`: handles `u_mode=0` (I420), `u_mode=1` (NV12), `u_mode=2` (Zero-copy VRAM via `WGL_NV_DX_interop2`), plus SDF anti-aliased rounded OLED corners (`u_size`, `u_radius`). | `YuvGlRenderer`, `WglDxInterop` |
| `src/native_mirror.rs` | Floating transparent frameless `eframe` window: smoked-glass Simulator pill toolbar, 8-edge resize, Phone Silhouette with clickable `Vol+`/`Vol-`/`Power` buttons, UI X-Ray overlay, Game Grid overlay, and 3-tab **droidagent Studio** (`Vitals`, `Inspect`, `Live`). | `NativeMirrorApp`, `run_native_mirror` |
| `src/diagnostics.rs` | Single batched `adb shell` telemetry collector (`dumpsys window/gfxinfo/meminfo/thermalservice` + PID-filtered `logcat`), `AppMode` detector, deterministic UX + 98th-percentile WCAG contrast auditor, and Markdown Review Packet formatter. | `AppMode`, `DiagnoseReport`, `collect_device_telemetry`, `audit_ux`, `format_ai_review_markdown` |
| `src/mcp.rs` | Native stdio JSON-RPC 2.0 MCP server (`2024-11-05`) implementing all 23 tools with lazy `AgentRuntime` startup and inline base64 JPEG content blocks. | `run_mcp_stdio`, `tools_schema`, `McpState` |
| `src/policy.rs` | Package guardrails (`allow_packages`, `deny_packages`, `confirm_packages` with `*` prefix wildcards) and sliding-window action rate limiter (`max_actions_per_minute`). | `Policy`, `Verdict` |
| `src/web.rs` | Optional Axum HTTP + WebSocket mirror server (`droidagent mirror --web` or MCP `android_open_mirror`) embedding `ui/index.html`. | `start_web_server`, `launch_desktop_window` |

### On-Device Android Server (Java -> DEX — `server/`)

| File | Responsibility |
|---|---|
| `server/build.py` | 1-command cross-platform builder (`javac --release 11` + Android SDK `d8 --min-api 26`, no Gradle, ~2s) outputting `assets/droidagent-server.jar`. |
| `server/src/dev/droidagent/Main.java` | `app_process` entrypoint: launches `VideoStreamer` thread, binds control `LocalServerSocket`, prints `DROIDAGENT_READY`, dispatches all 16 NDJSON RPC commands. |
| `server/src/dev/droidagent/VideoStreamer.java` | Hardware `MediaCodec` (`video/avc`, `AVCProfileMain`, `AVCLevel51`, 0 B-frames, low-latency) fed directly by `VirtualDisplay` input `Surface`; monitors rotation via `DisplayListener` and auto-restarts encoder on orientation changes. |
| `server/src/dev/droidagent/DisplayUtil.java` | Reflection wrappers for Android `DisplayManagerGlobal` / `SurfaceControl` across API 26–36+ to inspect display metrics, register rotation callbacks, and create zero-copy mirror `VirtualDisplay` surfaces. |
| `server/src/dev/droidagent/UiEngine.java` | Keeps a single warm `UiAutomation` instance alive (with `FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES`), isolates windows per `displayId` via `getWindowsOnAllDisplays()`, dumps compact node tuples (~4.5 ms), runs semantic lookup/tap/setText, and detects EN/RU permission dialogs. |
| `server/src/dev/droidagent/InputEngine.java` | Reflection wrapper over `InputManagerGlobal` / `InputManager.injectInputEvent` for 60 FPS `MotionEvent` touch/scroll/swipe and `KeyEvent` injection bound to `displayId`. |
| `server/src/dev/droidagent/JsonUtil.java` | Zero-dependency compact JSON parser & serializer (keeps `classes.dex` tiny at `~26 KB`). |

### Assets, UI, Examples & CI

| Path | Purpose |
|---|---|
| `assets/droidagent-server.jar` | Prebuilt on-device DEX JAR embedded into the Rust binary (so contributors don't need Android SDK unless editing `server/`). |
| `assets/icons/*.png` | Embedded icon sprites (`include_bytes!`) for window icon and toolbar buttons. |
| `ui/index.html` | Single-file WebCodecs browser client embedded into `src/web.rs` for `--web` / remote SSH mode. |
| `examples/policy.example.toml` | Sample guardrails policy file. |
| `integrations/artemis/` | Drop-in Google ARTEMIS `BaseDeviceDriver` (`ARTEMIS_DRIVER=droidagent`, ~83× faster `get_screen_data`) + setup guide. |
| `.github/workflows/ci.yml` | Cross-platform CI (`ubuntu-latest`, `macos-latest`, `windows-latest`): `cargo check` + `cargo test`. |
| `.github/workflows/release.yml` | Tag-triggered (`v*`) 4-target release build (`windows-x64`, `macos-arm64`, `macos-x64`, `linux-x64`) + GitHub Release artifact upload. |

---

## 3. End-to-End Architecture & Threading Model

```mermaid
flowchart TB
    subgraph Device["Android Device (app_process / dev.droidagent.Main)"]
        VD["VirtualDisplay Surface"] --> VS["VideoStreamer Thread (MAX_PRIORITY)<br/>MediaCodec H.264 Main L5.1"]
        DM["HandlerThread: droidagent-disp-mon<br/>Rotation Listener"] -.-> VS
        CTRL_SRV["Main Thread: Control LocalServerSocket<br/>NDJSON RPC Loop"] --> UIA["UiEngine (Warm UiAutomation)<br/>HandlerThread: droidagent-uia"]
        CTRL_SRV --> INP["InputEngine<br/>InputManagerGlobal"]
    end

    VS -- "adb forward tcp:video_port<br/>Binary Framed H.264" --> VREAD["Tokio Task: Video Reader<br/>30s RAM Ring + WS Broadcast"]
    VREAD -- "std::sync::mpsc (flags, Bytes)" --> DEC_TH["Dedicated OS Thread: H.264 Decoder<br/>Windows: D3D11 NVDEC + VideoProcessor<br/>macOS/Linux: OpenH264"]
    DEC_TH -- "VRAM GpuSharedFrame OR DecodedFrame<br/>+ repaint_cb()" --> UI_TH["Main OS Thread: eframe / OpenGL 3.3<br/>YuvGlRenderer + Phone Silhouette + Studio"]

    CTRL_SRV <-- "adb forward tcp:ctrl_port<br/>NDJSON RPC / Live Touch" --> RT["Tokio 2-Worker Runtime: AgentRuntime<br/>Policy Guardrails + Diagnostics + MCP"]
    UI_TH -. "spawn on TokioHandle" .-> RT
    MCP_IO["stdio JSON-RPC 2.0 (droidagent mcp)"] <--> RT
```

### Thread & Lock Discipline

1. **Tokio Runtime (`2` worker threads):** Configured explicitly in `src/main.rs` (`worker_threads(2)`) to avoid spawning 16+ idle threads on high-core CPUs. Handles the 2 TCP sockets, optional Axum web server, MCP stdio, and `spawn_blocking` calls for `adb shell` telemetry.
2. **Dedicated OS Decode Thread (`src/video.rs`):** Receives `(flags, Bytes)` over `std::sync::mpsc`. Runs COM/D3D11 or OpenH264 synchronously without blocking Tokio workers.
   - **Backlog Drop Guard:** Tracks `queued_nals` (`AtomicUsize`). If `rem > 10` packets are queued, sets `skipping_to_key = true`, requests an IDR keyframe via `keyframe_cb` (throttled to 500 ms), and drops non-keyframe NALs until the next `FLAG_KEYFRAME`. This eliminates cumulative latency drift.
3. **UI Main Thread (`eframe`/`glow`):** Owns the OpenGL 3.3 context and `WglDxInterop`.
   - Never blocks on `adb` or RPCs; all network/diagnostic work is spawned onto the passed `tokio::runtime::Handle` and results are returned via `std::sync::mpsc::Receiver` polled during `update()`.
   - `AgentRuntime::conn` is guarded by a `tokio::sync::Mutex` so RPC responses stay strictly paired with requests on the single NDJSON control socket.

---

## 4. Wire Protocols & Interfaces

### 4.1 Startup Handshake (`app_process` stdout)

`ServerSession::start` (`src/adb.rs`) runs:
1. `adb -s <serial> shell "pkill -f dev.droidagent.Main 2>/dev/null || true"` (frees Android's single `UiAutomation` slot).
2. `adb -s <serial> push <tmp>/droidagent-server.jar /data/local/tmp/droidagent-server.jar`.
3. `adb -s <serial> shell CLASSPATH=/data/local/tmp/droidagent-server.jar app_process / dev.droidagent.Main --video-socket=da_v_<tag> --ctrl-socket=da_c_<tag> --display-id=<id> --max-size=<sz> --bit-rate=<bps> --max-fps=<fps>`.
4. Reads stdout until it sees:
   ```text
   DROIDAGENT_READY video=da_v_123456 ctrl=da_c_123456 width=1080 height=2340 display_id=0 version=2.0.0
   ```
5. Spawns a background drain thread for remaining stdout (prevents pipe buffer deadlock on device).
6. Forwards two ephemeral local TCP ports to `localabstract:da_v_<tag>` and `localabstract:da_c_<tag>`.

### 4.2 Video Socket Binary Protocol (Big-Endian)

Emitted by `VideoStreamer.java`, parsed by `VideoHub::start` (`src/video.rs`), and forwarded verbatim over `/ws/video` in `--web` mode:

**1. Session / Resize Header (`17 bytes`):**
```text
[u8  type = 0x01]
[u32 enc_width]       // Aligned encoder output width
[u32 enc_height]      // Aligned encoder output height
[u32 device_width]    // Logical Android display width (used for touch mapping)
[u32 device_height]   // Logical Android display height
```
Sent once on connect and re-sent automatically whenever the device rotates (`DisplayListener` triggers encoder restart).

**2. Video Frame Packet (`14 + len bytes`):**
```text
[u8  type = 0x02]
[u8  flags]           // bit 0 (0x01) = FLAG_CONFIG (SPS/PPS), bit 1 (0x02) = FLAG_KEYFRAME (IDR)
[i64 pts_us]          // MediaCodec presentationTimeUs
[u32 len]             // Payload length in bytes
[u8; len] payload     // Raw Annex-B H.264 NAL units (00 00 00 01 ...)
```

### 4.3 Control Socket NDJSON Protocol

Line-delimited UTF-8 JSON (`\n` terminated) over `localabstract:da_c_<tag>`:

- **Request:** `{"id": 1, "cmd": "<name>", "display_id": 0, ...}\n`
- **Response:** `{"id": 1, "ok": true, ...}\n` or `{"id": 1, "ok": false, "error": "CODE", ...}\n`
- **Fire-and-Forget Mode:** For `input.touch` and `input.scroll`, omitting `"id"` tells `Main.java` to skip sending a JSON reply—enabling zero-roundtrip 60 FPS mouse drag and wheel scrolling (`AgentRuntime::touch_live` / `scroll_live`).

#### All 16 On-Device RPC Commands (`Main.java`)

| Command | Key Request Fields | Behavior / Response |
|---|---|---|
| `ping` / `action.sync` | *(none)* | Returns `ok`, `ts_ns`. |
| `video.keyframe` | *(none)* | Calls `PARAMETER_KEY_REQUEST_SYNC_FRAME` on active `MediaCodec`. |
| `device.info` | `display_id` | Returns `version`, `sdk`, `release`, `model`, `manufacturer`, `width`, `height`, `package`, `activity`. |
| `ui.dump` | `max_nodes` (250), `max_depth` (25), `include_invisible` (false) | Walks `displayId` windows via warm `UiAutomation`, returns `ui_tree` (see tuple schema below). |
| `node.find` | `text`, `desc`, `rid`, `cls`, `exact`, `clickable_only` | Returns up to 25 matched nodes with `bounds` and `center`. |
| `node.tap` | same as `node.find` + `index`, `duration_ms`, `timeout_ms` | Polls every 80 ms up to `timeout_ms`, taps center of matched node, returns `x`, `y`, `node` (or `NODE_NOT_FOUND`). |
| `node.type` | `value`, `rid`, `desc`, `text` | Calls `ACTION_SET_TEXT` on matching editable node -> falls back to focused node -> falls back to key events. |
| `dialog.handle` | `action` (`allow`/`deny`/`dismiss`), `tap` (bool) | Detects EN/RU permission & alert dialogs (`permissioncontroller` / `packageinstaller` + button text/rid heuristics) and optionally taps. |
| `input.touch` | `action` (`down`/`move`/`up`), `x`, `y` | Low-latency single-pointer `MotionEvent` injection. Reply omitted if `id` is absent. |
| `input.scroll` | `x`, `y`, `h`, `v` | Native `ACTION_SCROLL` (`AXIS_HSCROLL` / `AXIS_VSCROLL`). Reply omitted if `id` is absent. |
| `input.tap` | `x`, `y`, `duration_ms`, `times`, `delay_ms` | Complete down->sleep->up tap with `ts_ns` ACK. |
| `input.swipe` | `x1`, `y1`, `x2`, `y2`, `duration_ms` | Interpolated multi-step swipe with `ts_ns` ACK. |
| `input.key` | `keycode`, `meta_state` | Down+up `KeyEvent` injection. |
| `input.text` | `text`, `clear` | If `clear=true`, attempts `replaceFocusedText` first; otherwise injects text. |
| `clipboard.set` | `text`, `paste` | Sets arbitrary UTF-8 text on the Android clipboard via `IClipboard` reflection (API 26-37+), optionally sending `KEYCODE_PASTE`. |
| `input.replace_text` | `text` | Replaces focused editable text via `ACTION_SET_TEXT` with fallback. |

#### Compact UI Tree Schema (`ui.dump`)

To minimize JSON tokens for LLMs and parsing overhead, every node in `ui_tree.nodes` is a 7-element array:

```json
[idx, text, desc, rid, cls, [left, top, right, bottom], flags]
```

`flags` bitmask (`UiEngine.java`):
- `1` (`0x01`): `CLICKABLE`
- `2` (`0x02`): `SCROLLABLE`
- `4` (`0x04`): `EDITABLE`
- `8` (`0x08`): `CHECKABLE`
- `16` (`0x10`): `CHECKED`
- `32` (`0x20`): `FOCUSED`
- `64` (`0x40`): `ENABLED`

### 4.4 Optional Web Mirror HTTP/WS Routes (`src/web.rs`, `--web`)

| Method & Route | Purpose |
|---|---|
| `GET /` | Embedded single-file WebCodecs UI (`ui/index.html`). |
| `GET /ws/video` | Binary WebSocket replay (`PKT_SESSION` + `SPS/PPS` + latest GOP) followed by live H.264 broadcast. |
| `GET /ws/ctrl` | JSON WebSocket for interactive touch/key/tap/swipe commands + live `HudEvent` push. |
| `GET /api/state` | Current session metadata, video stats, cached `ui_nodes`, and recent HUD events. |
| `POST /api/ui` | Fresh `ui.dump`. |
| `POST /api/pause` / `POST /api/resume` | Human Takeover toggle. |
| `POST /api/dialog` | Trigger `dialog.handle`. |
| `GET /api/audit` | Run `compose_audit()`. |
| `GET /api/clip.h264` | Download last 30s raw Annex-B H.264 clip from RAM ring buffer. |
| `GET /api/frame.jpg` | On-demand JPEG frame snapshot. |

### 4.5 Native MCP Server (`droidagent mcp`: `src/mcp.rs`)

- **Transport:** JSON-RPC 2.0 over stdin/stdout (newline-delimited JSON), protocol version `2024-11-05`.
- **Lazy Connection & Auto-Reconnect:** `android_list_devices` works without starting the device server; all other tools call `McpState::ensure_runtime()` on first use and keep the session hot. If the control socket drops (`os error 10053`/`10054`/`BrokenPipe`/EOF), `dispatch_with_reconnect()` drops the dead runtime, reconnects, and retries once.
- **All 32 Tools (full parameter table in [docs/FEATURES.md](docs/FEATURES.md)):**
  - **Diagnostics & Review (6):** `android_diagnose`, `android_motion_storyboard`, `android_perf_vitals`, `android_logcat`, `android_ux_audit`, `android_compose_audit`
  - **Perception & Evidence (4):** `android_observe`, `android_assert_state`, `android_wait_for_change`, `android_save_clip`
  - **Semantic Actions (4):** `android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog`
  - **Direct Input & Scrolling (6):** `android_tap` *(supports `expect_frame_id`, `humanize`)*, `android_long_press`, `android_scroll`, `android_swipe` *(supports `expect_frame_id`, `humanize`)*, `android_type`, `android_key`
  - **Media, Clipboard & Control (6):** `android_send_post`, `android_push_media`, `android_set_clipboard`, `android_wake_screen`, `android_list_apps`, `android_read_notifications`
  - **Apps, Mirror & Guardrails (6):** `android_launch_app` *(supports `wait_ready_ms`)*, `android_open_mirror`, `android_pause`, `android_resume`, `android_device_info`, `android_list_devices`

### 4.6 Environment Variables & Policy Configuration

| Variable | Default | Effect |
|---|---|---|
| `ADB_PATH` | Auto-detected (`PATH`, `ANDROID_HOME`, SDK defaults) | Explicit path to `adb` / `adb.exe`. |
| `DROIDAGENT_SERIAL` | First authorized `device` | Target device serial for `droidagent mcp`. |
| `DROIDAGENT_DISPLAY_ID` | `0` | Target Android display ID (e.g., virtual display sandbox) for `mcp`. |
| `DROIDAGENT_POLICY` | *(unset)* | Path to TOML policy file (overrides env policy vars in `mcp`). |
| `DROIDAGENT_ALLOW_PACKAGES` | *(empty = allow all)* | Comma-separated allowlist (supports trailing `*`, e.g. `com.myapp.*`). |
| `DROIDAGENT_DENY_PACKAGES` | *(empty)* | Comma-separated denylist (evaluated first; e.g. `com.bank.*`). |
| `DROIDAGENT_CONFIRM_PACKAGES` | *(empty)* | Packages returning `CONFIRM_REQUIRED` on `android_launch_app`. |
| `DROIDAGENT_MAX_RPM` | `0` (unlimited) | Max AI actions per 60-second sliding window (`RATE_LIMITED` when exceeded). |
| `DROIDAGENT_SW_DECODE` | `0` | Set to `1` to force `OpenH264` software decoding on Windows. |
| `DROIDAGENT_NO_GPU_INTEROP` | `0` | Set to `1` to disable `WGL_NV_DX_interop2` and use D3D11 staging NV12 (for RDP/VMs). |
| `DROIDAGENT_DEBUG_DEC` | `0` | Set to `1` to print Media Foundation / DXVA / aperture / frame-latency diagnostics to stderr. |

---

## 5. Video Pipeline Deep Dive (Zero-Copy GPU + Cross-Platform Fallback)

### Pluggable Decoder Abstraction (`src/decoder/mod.rs`)

Every decoder implements:

```rust
pub trait H264Decoder: Send {
    fn name(&self) -> &'static str;
    fn decode(&mut self, flags: u8, nal: &[u8], out: &mut DecodedFrame) -> Result<bool>;
    #[cfg(windows)]
    fn gpu_share(&self) -> Option<Arc<Mutex<d3d11_share::GpuSharedFrame>>> { None }
}
```

### Three Render Modes in `YuvGlRenderer` (`src/yuv_gl.rs`)

| `u_mode` | `PixelLayout` | Platform / Trigger | Data Path |
|---|---|---|---|
| **`2`** | `GpuShared` | Windows + WGL interop (default) | NVDEC decodes to `ID3D11Texture2D` NV12 -> `ID3D11VideoProcessor` converts BT.601 limited->full & crops aperture to `vp_tex` (`R8G8B8A8_UNORM`) -> VRAM `CopyResource` to `rgba_tex` -> `Flush()` -> `wglDXLockObjectsNV` -> OpenGL samples `rgba_tex` directly. **Zero CPU copies.** |
| **`1`** | `Nv12` | Windows with `DROIDAGENT_NO_GPU_INTEROP=1` or unsupported GL driver (RDP/VM) | Hardware NVDEC -> D3D11 staging readback -> uploads `R8` (`Y`) + `RG8` (`UV`) textures -> GLSL BT.601 conversion. |
| **`0`** | `I420` | macOS, Linux, or `DROIDAGENT_SW_DECODE=1` | `OpenH264` decodes to planar `Y/U/V` (`DecodedFrame` reused buffers) -> uploads 3 `R8` textures -> GLSL BT.601 conversion. |

### On-Demand Snapshots, Grid & Storyboards (`src/video.rs`)

- **`grab_rgba_snapshot()`:**
  - If `GpuShared` is active, locks `GpuSharedFrame` and calls `readback_rgba()` (~2–3 ms staging copy).
  - Otherwise converts `DecodedFrame` (`Nv12` or `I420`) to RGBA8 on CPU.
- **`grab_jpeg_with_grid(quality, max_size, draw_grid)`:** Downscales with aspect-ratio preservation, optionally draws a semi-transparent 4×8 `A1..D8` labeled pixel grid (with built-in 5×7 font, auto-enabled in `GameCanvas` mode so LLMs can click game canvases accurately), and encodes JPEG (`jpeg-encoder`).
- **`capture_motion_storyboard_rgba/jpeg(interval_ms, ...)`:** Captures 4 live frames spaced by `interval_ms` (`120..1200`), composites them into a `2×2` grid with `T+0.00s`..`T+0.96s` badges and `frame_id` labels, and returns both raw RGBA (for Studio PNG/clipboard) or JPEG (for MCP inline image).
- **`export_clip_h264(seconds)`:** Concatenates `sps_pps_raw` + packets from the 30s / 8 MB RAM ring starting at the earliest keyframe inside the requested window (<1 ms).

---

## 6. Full-Picture AI Diagnostics Engine (`src/diagnostics.rs`)

When an AI calls `android_diagnose` or a user clicks **Sync / Copy AI Review** in Studio, `AgentRuntime::diagnose()` executes:

1. **Single Batched `adb shell` Command (~60–110 ms, zero root):**
   Uses explicit `---DA_*---` section markers to collect in **one** shell invocation:
   - Focused window & activity (`dumpsys window displays`, prioritizing `mCurrentFocus` over `mFocusedApp`).
   - Display density (`wm density`), dark mode (`cmd uimode night`), locale (`getprop persist.sys.locale`).
   - Foreground app PID (`pidof <pkg>`).
   - Frame pacing (`dumpsys gfxinfo <pkg>` -> total frames, janky frames, jank %, `p50/p90/p95/p99` ms, missed VSync, slow UI/GPU).
   - Memory (`dumpsys meminfo <pkg>` -> Total PSS, Java Heap, Native Heap, Graphics MB).
   - Thermal (`dumpsys thermalservice`).
   - High-signal PID-filtered `logcat -d -v time --pid=<pid>` (keeps crashes, FATAL/ANR, `E`/`W`, `Choreographer` skipped frames, and game/framework engine tags: Unity, Godot, Unreal, Flutter).
2. **`AppMode` Auto-Classification:**
   - `GameCanvas`: Unity/Godot/Unreal logcat hints, `SurfaceView`/`GLSurfaceView`/`UnityPlayer` activity/nodes, or sparse UI tree (`<= 2` nodes).
   - `Flutter`: Flutter engine logs or `FlutterView`.
   - `Compose`: `ComposeView` / `androidx.compose` class hints from `UiEngine`.
   - `AndroidViews`: Default native Android View hierarchy.
3. **Deterministic UX & Layout Auditor (`audit_ux`):**
   - `SMALL_TOUCH_TARGET`: Clickable nodes `< 48dp` (computed using live `density_dpi`).
   - `LOW_CONTRAST`: Samples the RGBA frame inside each text node's bounding box; computes WCAG 2.1 contrast ratio between median background luminance and the furthest 2% foreground glyph tail (eliminates false positives on thin fonts).
   - `OVERLAPPING_CLICKABLES`: Significant bounding-box intersection between sibling clickable elements.
   - `SAFE_AREA_COLLISION`: Interactive controls colliding with top status bar / notch or bottom gesture bar.
   - `UNLABELED_CLICKABLE`: Clickable buttons lacking `text`, `desc`, and `rid`/`testTag`.
   - `COMPOSE_MISSING_TAGS`: Compose screen with `rid_count == 0`.
   - `BLANK_SCREEN`: Near-zero pixel variance across sampled frame.
4. **Markdown Review Packet (`format_ai_review_markdown`):** Produces a ready-to-paste structured Markdown report combining environment, vitals, top findings, and filtered logcat snippets.

---

## 7. Floating Native UI & Studio Architecture (`src/native_mirror.rs`)

### Visual & Window Design
- **Frameless Per-Pixel Transparent Window:** `ViewportBuilder::with_decorations(false).with_transparent(true)` + `eframe::App::clear_color() -> [0.0; 4]`.
- **8-Direction Frameless Resize:** Custom edge/corner hit-test (`6 px` margin) sends `ViewportCommand::BeginResize(ResizeDirection)` while dragging the smoked-glass top bar sends `ViewportCommand::StartDrag`.
- **Top Smoked-Glass Pill Toolbar:** Shows live status dot, device model (`SM-S911B` or generic), FPS readout, Pause (`Alt+P`), UI X-Ray (`Alt+X`), Clip Save, Phone Silhouette toggle (`Alt+B`), Always-on-Top Pin (`Alt+T`), Clipboard Screenshot (`Ctrl+S`), Studio toggle (`Tab`), Minimize, and Close.
- **Phone Silhouette (`Alt+B`):** Brand-neutral metallic bezel drawn around the OpenGL OLED quad, SDF-clipped rounded display corners (`u_radius`), top earpiece slit + punch-hole camera, and clickable right-side hardware buttons (`Vol+`, `Vol-`, `Power`) that send `input.key` (`24`, `25`, `26`).
- **Floating Rounded Studio Drawer (`Tab`):**
  - Top header with decoder badge (`NVDEC` / `SW`), `AppMode` badge (`GAME`/`COMPOSE`/`FLUTTER`/`VIEWS`), package/activity, and `Sync`.
  - Primary CTA row: **`Copy AI Review`** (copies Markdown packet + saves PNG screenshot path) & **`Motion 2×2`** (captures 2×2 storyboard, copies image to clipboard, saves PNG).
  - Three segmented tabs:
    - **`Vitals`:** Live FPS sparkline, Jank% / RAM PSS / P95 tiles, Thermal badge, clickable UX/Health findings (clicking highlights exact node rectangle on the live phone canvas!).
    - **`Inspect`:** UI X-Ray toggle (`Alt+X`), Game Coordinate Grid toggle (`Alt+G`), hovered node inspector (`Alt+Click` copies MCP selector), full findings list.
    - **`Live`:** PID-filtered `logcat` viewer + Agent Action Timeline.
  - Compact bottom device dock (`Back`, `Home`, `Apps`, `Allow` dialog handler, `Power`, and inline text input).

---

## 8. Critical Invariants & Hard-Won Gotchas (DO NOT BREAK!)

Every item below was hit and fixed on real hardware. **Read before modifying video, shader, UI, or server code:**

1. **Unconstrained Baseline + Level 4.2 silently disables Windows DXVA/NVDEC:**
   - Qualcomm `MediaCodec` with `AVCProfileBaseline` emits `profile_idc=66, constraint_set1_flag=0`, and `1080×2340` has `9,996` macroblocks (exceeding Level 4.2's `8,704` limit).
   - Microsoft `MSH264DecoderMFT` silently falls back to multi-threaded CPU decoding *even while returning `IMFDXGIBuffer` surfaces* (jumping CPU from 2.6% to ~23%!).
   - **Invariant:** Keep `AVCProfileMain` + `AVCLevel51` + `KEY_MAX_B_FRAMES=0` in `VideoStreamer.java`, and keep `CODECAPI_AVDecVideoAcceleration_H264=1`, `CODECAPI_AVLowLatencyMode=1`, and `MF_MT_INTERLACE_MODE=Progressive` in `src/decoder/mf_win.rs`.

2. **8 px Green Right Stripe (`1088` coded vs `1080` visible):**
   - `MF_MT_FRAME_SIZE` returns 16-px-aligned macroblock dimensions (`1088×2352`), leaving green padding on the right/bottom edge.
   - **Invariant:** Always read `MF_MT_MINIMUM_DISPLAY_APERTURE` (`MFVideoArea`) in `mf_win.rs` and crop with `VideoProcessorSetStreamSourceRect`.

3. **NVIDIA `WGL_NV_DX_interop2` Freezes Permanently on Frame #1:**
   - Registering a texture bound directly as an `ID3D11VideoProcessorOutputView` with `WGL_ACCESS_READ_ONLY_NV` causes NVIDIA WGL interop to cache frame #1 forever.
   - **Invariant:** Keep two VRAM textures in `GpuSharedFrame`: `vp_tex` (Video Engine target) and `rgba_tex` (3D target). Copy `CopyResource(rgba_tex, vp_tex)` + `d3d_ctx.Flush()`, register `rgba_tex` with **`WGL_ACCESS_READ_WRITE_NV`**, and call `gl.flush()` before `wglDXUnlockObjectsNV`.

4. **COM Refcount Leaks via `windows` Crate `ManuallyDrop`:**
   - `MFT_OUTPUT_DATA_BUFFER::pSample` and `D3D11_VIDEO_PROCESSOR_STREAM::pInputSurface` are `ManuallyDrop<Option<...>>`. Dropping the struct without `ManuallyDrop::take(...)` leaks COM objects every frame until VRAM is exhausted.
   - **Invariant:** Always `ManuallyDrop::take` both fields after `ProcessOutput` / `VideoProcessorBlt`.

5. **`openh264 0.9` Multi-Threading Segfault:**
   - Setting `DecoderConfig::num_threads` in `openh264 0.9` causes native crashes on resolution changes.
   - **Invariant:** Never set `num_threads`; always configure `.flush_after_decode(Flush::NoFlush)`.

6. **`egui` Premultiplied White Glow Artifact:**
   - `Color32::from_rgba_premultiplied(255, 255, 255, 18)` renders as additive bright white lines in `egui` (because RGB > A violates premultiplication).
   - **Invariant:** Always use solid dark RGB hairlines (e.g. `Color32::from_rgb(31, 39, 53)`) or `Color32::from_rgba_unmultiplied(...)`.

7. **Transparent Frameless Window Artifacts (`egui` + OpenGL + DWM):**
   - **Invariants:**
     - Override `eframe::App::clear_color` -> `[0.0, 0.0, 0.0, 0.0]`.
     - Pass `.show_separator_line(false)` on all `TopBottomPanel` and `SidePanel` instances (otherwise `egui` draws a 1 px white divider across transparent gaps).
     - Keep `CentralPanel` inner padding strictly greater than the Phone Silhouette `outer_pad` (~15 px) so the top bezel and side buttons are never clipped.
     - Use `gl.blend_func_separate(SRC_ALPHA, ONE_MINUS_SRC_ALPHA, ONE, ONE_MINUS_SRC_ALPHA)` in `src/yuv_gl.rs` so DWM compositor alpha stays `1.0` inside the OLED screen while anti-aliased corners feather cleanly to `0.0`.

8. **Linux CI `winit` Feature Requirement:**
   - `eframe` with `default-features = false` omits Linux windowing backends and fails to compile on Ubuntu CI.
   - **Invariant:** Keep `eframe = { version = "0.31", default-features = false, features = ["default_fonts", "glow", "x11", "wayland"] }` in `Cargo.toml`.

9. **Android Single `UiAutomation` Slot (`UIA_CONNECT_FAILED`):**
   - Android permits only one active `UiAutomation` connection at a time. An orphaned `app_process` causes subsequent sessions to fail UI dumps.
   - **Invariant:** Keep the pre-launch `pkill -f dev.droidagent.Main` in `ServerSession::start`.

10. **WCAG Contrast False Positives on Thin Fonts:**
    - Thin text glyphs cover only 3–8% of a node's bounding box, so naive mean/25th-percentile sampling measures the background twice.
    - **Invariant:** Keep the median-background vs. furthest-2%-tail luminance calculation in `estimate_box_contrast` (`src/diagnostics.rs`).

11. **MCP `stdin` Theft by Inherited Child Processes:**
    - `droidagent mcp` speaks JSON-RPC 2.0 over `stdin`/`stdout`. If `adb shell app_process` (or any `adb`/browser child) inherits `stdin`, `adb shell` reads from the pipe and silently swallows subsequent MCP requests!
    - **Invariant:** Every `Command::new(...)` in `src/adb.rs`, `src/diagnostics.rs`, and `src/web.rs` MUST set `.stdin(Stdio::null())` (and pass `"-n"` to `adb shell` for long-lived `app_process`), and fire-and-forget spawns must also set `.stdout(Stdio::null()).stderr(Stdio::null())`.

---

## 9. Fork & Extension Cookbooks

### Cookbook A: Adding Native Hardware Decoding for macOS (VideoToolbox) or Linux (VA-API / Vulkan Video)

The codebase is explicitly structured so adding a new OS hardware decoder touches **only 2–3 files**:

1. Create `src/decoder/vt_macos.rs` (`#[cfg(target_os = "macos")]`) or `src/decoder/vaapi_linux.rs` (`#[cfg(target_os = "linux")]`).
2. Implement `H264Decoder`:
   - **Phase 1 (Fastest win, ~3–5% CPU, zero OpenGL interop risk):** Output `PixelLayout::Nv12` into `DecodedFrame` (`y` + interleaved `u` UV plane). `YuvGlRenderer` already supports `u_mode = 1` (NV12 GPU shader) out of the box!
   - **Phase 2 (True Zero-Copy, ~1–2% CPU):** Mirror `d3d11_share.rs`:
     - **macOS:** Decode via `VTDecompressionSession` into an `IOSurface`-backed `CVPixelBuffer` (`kCVPixelFormatType_32BGRA` or `420YpCbCr8BiPlanarVideoRange`) and bind via `CGLTexImageIOSurface2D` inside `src/yuv_gl.rs`.
     - **Linux:** Export VA-API `VASurfaceID` as DMA-BUF (`vaExportSurfaceHandle`) -> `EGLImageKHR` -> `glEGLImageTargetTexture2DOES`.
3. Register the decoder in `src/decoder/mod.rs::create_best_decoder` behind `#[cfg(...)]` and respect `DROIDAGENT_SW_DECODE=1`.
4. Verify with `droidagent bench` and live CPU sampling.

### Cookbook B: Adding a New MCP Tool

1. **Optional device capability:** If it needs a new on-device action, add a `case "my.cmd":` in `server/src/dev/droidagent/Main.java`, rebuild `assets/droidagent-server.jar` with `python server/build.py`.
2. **Host runtime method:** Add `pub async fn my_action(&self, ...) -> Result<Value>` in `src/control.rs` (call `self.guard_input(false)?` if it mutates device state!).
3. **MCP schema & handler (`src/mcp.rs`):**
   - Add tool JSON schema entry to `tools_schema()`.
   - Add matching `if name == "android_my_tool"` branch in `McpState::dispatch()`.
   - Return `Vec<Value>` with `{"type": "text", "text": "..."}` and optional `{"type": "image", "data": b64, "mimeType": "image/jpeg"}`.
4. Update the tool count & table in `README.md` and `HANDOFF.md`.

### Cookbook C: Modifying & Rebuilding the On-Device Android DEX Server

Requires JDK 17+ (`javac` in `PATH`) and Android SDK (`ANDROID_HOME` or standard SDK path with `platforms/android-*` and `build-tools/*/d8`). **No Gradle required:**

```bash
# Edit Java files under server/src/dev/droidagent/
python server/build.py
# Emits assets/droidagent-server.jar (~24 KB)

# Re-embed into Rust binary
cargo build --release
```

> **Tip:** Commit the rebuilt `assets/droidagent-server.jar` alongside your `server/src/` changes so Rust-only contributors and GitHub Actions CI can build without installing Android SDK.

### Cookbook D: Adding a New Studio Tab or Deterministic UX Audit Rule

- **New UX audit rule:** Add a check inside `audit_ux()` in `src/diagnostics.rs` pushing a `UxIssue { severity, code, title, detail, bounds, selector }`. It automatically appears in:
  - Studio `Vitals` & `Inspect` tabs (with clickable phone spotlight if `bounds: Some([l,t,r,b])` is set!)
  - `Copy AI Review` Markdown packet
  - MCP `android_diagnose` and `android_ux_audit` responses
- **New Studio tab:** Add a variant to `StudioTab` in `src/native_mirror.rs`, add its button to the segmented tab bar, and keep heavy telemetry gated behind `if self.studio_open` so idle CPU stays `<0.5%` when Studio is collapsed.

### Cookbook E: High-Impact Roadmap Ideas for Forkers

| Idea | Where to Hook In | Effort |
|---|---|---|
| **macOS VideoToolbox HW Decoder** | `src/decoder/vt_macos.rs` + `src/decoder/mod.rs` | Medium |
| **Linux VA-API / Vulkan Video Decoder** | `src/decoder/vaapi_linux.rs` + `src/decoder/mod.rs` | Medium |
| **Android Audio Streaming (Opus/PCM)** | 3rd `LocalServerSocket` using `AudioRecord` (`PlaybackCapture`) in `server/` + `cpal` on host | Medium |
| **MP4 Container Export for Clips** | Wrap `export_clip_h264` Annex-B bytes with a lightweight pure-Rust MP4 muxer (zero FFmpeg!) | Small |
| **Managed Virtual Display Sandbox (`--sandbox`)** | Create a headless `VirtualDisplay` on-device (`DisplayManager.createVirtualDisplay`) + launch app on its `displayId` so AI works in the background without touching the physical screen | Medium |
| **Multi-Device Studio Switcher** | Device selector pill in toolbar calling `adb::list_devices` and swapping `AgentRuntime` | Small |

---

## 10. Build, Test, Benchmark & Release Runbook

### Local Builds

```bash
# macOS / Linux / Windows (with MSVC Build Tools in PATH)
cargo build --release
# Output: target/release/droidagent (or droidagent.exe)
```

- **Linux system prerequisites:**
  ```bash
  sudo apt-get install -y \
    libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
    libxkbcommon-dev libssl-dev libgtk-3-dev libgl1-mesa-dev
  ```
- **Windows MSVC note:** Ensure `vcvars64.bat` (Visual Studio Build Tools with C++ Desktop workload + `msvcrt.lib`) is initialized in the shell if `link.exe` reports missing standard libraries.

### Verification & Diagnostic Commands

```bash
# 1. Static check & unit tests
cargo check
cargo test

# 2. Environment & device sanity check
./target/release/droidagent doctor

# 3. Live latency, UI dump, JPEG, and clip benchmark
./target/release/droidagent bench

# 4. Verify hardware DXVA / NVDEC path on Windows (stderr logs decoder mode & aperture)
DROIDAGENT_DEBUG_DEC=1 ./target/release/droidagent mirror

# 5. Test cross-platform software fallback path
DROIDAGENT_SW_DECODE=1 ./target/release/droidagent mirror

# 6. Smoke-test MCP server over stdio
printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}\n' | ./target/release/droidagent mcp
```

### CI/CD & Tag Release Flow

- Every push/PR to `main` runs `.github/workflows/ci.yml` across `ubuntu-latest`, `macos-latest`, and `windows-latest`.
- Pushing a version tag (`v1.x.y`) runs `.github/workflows/release.yml`, compiling and attaching all 4 standalone binaries to the GitHub Release automatically:
  - `droidagent-windows-x64.exe`
  - `droidagent-macos-arm64`
  - `droidagent-macos-x64`
  - `droidagent-linux-x64`
