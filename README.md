# droidagent

**Standalone `scrcpy`-level Native GPU Android Mirror, AI Studio & Semantic MCP Runtime — one single `8.7 MB` native Rust binary.**

**No `scrcpy` fork. No browser/Edge needed. No helper APK. No root. No Python. No FFmpeg/SDL3 DLLs.**

* **On-device server (`23.8 KB` DEX embedded in the binary):** launched via `app_process` over dual abstract `LocalServerSocket`s — hardware `MediaCodec` H.264 directly from `DisplayManager` `VirtualDisplay` (exact native `1080×2340`, 60 FPS, `COLOR_RANGE_LIMITED`, zero B-frames, dynamic rotation restart) + lazy warm `UiAutomation` (`displayId`-isolated via `getWindowsOnAllDisplays`) + `InputManagerGlobal` live touch/scroll/key injection.
* **Native GPU Mirror & AI Studio (`droidagent mirror`):** opens a sleek native GPU window (`eframe`/`egui` + OpenGL) with **zero browser overhead**, **zero left/right black bars**, and **zero WebCodecs freezes**:
  * **100% full-bleed phone by default** (matches `scrcpy` edge-to-edge)
  * **Dynamic Island floating hover dock** (fades in smoothly when mouse moves near top edge, vanishes when idle)
  * **1-Click Clipboard Screenshot (`Ctrl+S` or `📋`):** copies crisp full-res `1080×2340` Android frame straight into your OS clipboard — immediately press `Ctrl+V` into Telegram, Slack, Discord, or IDE chat!
  * **UI X-Ray (`Alt+X` / `⊞`):** emerald/cyan UI node boxes + floating tooltip near cursor + `Alt+Click` copies MCP selector
  * **Instant 30s H.264 Clip (`⏺`):** dumps last 30 seconds straight from RAM in `< 1 ms`
  * **Optional `--web` mode:** `droidagent mirror --web` serves the browser HUD for remote SSH/CI sessions
* **Native Rust MCP Server (`droidagent mcp` — 18 tools):** zero Python required. Returns **inline base64 JPEG (`type: "image"`)** (`~11 ms`) + warm `~4–5 ms` UI tree, semantic actions (`android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog`, `android_compose_audit`), `policy.toml` guardrails, and `android_save_clip`.

---

## Real Benchmarks (Samsung Galaxy S23, Android 17 / API 37, USB)

| Metric | Stock `adb` | **`droidagent` 2.1** | Difference |
|---|---:|---:|---:|
| **Distribution** | CLI only | **Single `8.71 MB` binary** (`0` DLLs, `0` browser, `0` Python) | Self-contained |
| **Live Mirror** | None | **Native GPU window (`1080×2340`, 60 FPS, `0` bars)** | `scrcpy`-level stability |
| **Warm UI tree** | `2,210.0 ms` | **`4.1–5.0 ms`** | **~450× faster** |
| **Full-res JPEG from live H.264** | `1,236.9 ms` (`2.24 MB` PNG) | **`11.30 ms`** (`42.6 KB` JPEG) | **109× faster, 53× smaller** |
| **Save last 30s H.264 clip** | `scrcpy --record` + `ffmpeg` | **`0.13 ms`** (`63.7 KB` from RAM) | **Instant** |
| **MCP `android_observe`** | Manual file | **Inline `image` block + UI tree** | Works in any MCP IDE |

---

## Quick Start

```bash
# 1. Check adb, connected devices & embedded 23.8 KB server JAR
droidagent doctor

# 2. Launch native GPU mirror (zero browser!)
droidagent mirror

# 3. Optional remote web mirror (for SSH / browser)
droidagent mirror --web

# 4. Run live latency & H.264 benchmark
droidagent bench
```

### Mirror Shortcuts
* **Left-click & drag:** live multi-point touch / smooth 60 FPS scrolling
* **Right-click:** Android Back | **Middle-click:** Android Home | **Wheel:** native `ACTION_SCROLL`
* **`Ctrl+S` (or `📋` in hover dock):** copy full-res Android screenshot straight to OS clipboard (`Ctrl+V` in any chat!)
* **`Ctrl+V`:** paste clipboard text directly into the phone
* **`Alt+X`:** toggle UI X-Ray (`Alt+Click` copies MCP selector)
* **`Alt+P`:** Pause / Resume AI Agent (Human Takeover)
* **`F11` / `Alt+Enter`:** native Fullscreen (`Esc` exits)
* **`Tab`:** toggle collapsible AI Studio Drawer (window auto-widens so phone never shrinks)

---

## Connect to AI IDEs (MCP — Zero Python)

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

## Build from Source
```bash
python server/build.py     # compiles 23.8 KB embedded DEX (javac + d8, ~2s, no Gradle)
cargo build --release      # outputs single ~8.7 MB binary: target/release/droidagent.exe
```

## License
Apache-2.0
