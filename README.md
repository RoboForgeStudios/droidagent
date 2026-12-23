# droidagent

**Standalone `scrcpy`-level Native GPU Android Mirror, AI Studio & Semantic MCP Runtime — one single `9.2 MB` native Rust binary with ZERO external DLLs.**

**No `scrcpy` fork. No browser/Edge needed. No helper APK. No root. No Python. No FFmpeg/SDL DLLs.**

* **On-device server (`23.8 KB` DEX embedded in the binary):** launched via `app_process` over dual abstract `LocalServerSocket`s — hardware `MediaCodec` H.264 (`Main Profile Level 5.1`, `0` B-frames, `COLOR_RANGE_LIMITED`, exact native `1080×2340`, 60 FPS, dynamic rotation restart) + lazy warm `UiAutomation` (`displayId`-isolated via `getWindowsOnAllDisplays`) + `InputManagerGlobal` live touch/scroll/key injection.
* **Zero-Copy Hardware GPU Video Pipeline (Cross-Platform):**
  * **Windows (0 external DLLs):** Built-in `MediaFoundation` (`CLSID_MSH264DecoderMFT` + `D3D11` NVDEC / QuickSync / VCN) → `ID3D11VideoProcessor` hardware `NV12→RGBA8` color conversion & crop directly inside VRAM → `WGL_NV_DX_interop2` zero-copy OpenGL draw (**0 bytes copied over PCIe during live mirroring**, on-demand `~7 ms` VRAM readback only when pressing `Ctrl+S` or calling MCP `android_observe`).
  * **Linux / macOS / Fallback:** Automatic pluggable `H264Decoder` trait (`OpenH264` + direct GPU OpenGL `NV12`/`I420` BT.601 fragment shader). Override anytime with `DROIDAGENT_SW_DECODE=1` or `DROIDAGENT_NO_GPU_INTEROP=1`.
* **Native GPU Mirror & Pro AI Studio (`droidagent mirror`):** sleek native GPU window (`eframe`/`egui` + `glow` OpenGL) with **zero browser overhead**, **zero left/right black bars**, and **zero WebCodecs freezes**:
  * **100% full-bleed phone by default** (matches `scrcpy` edge-to-edge)
  * **Dynamic Island floating hover dock** with embedded Google Material Symbols Rounded icons
  * **1-Click Clipboard Screenshot (`Ctrl+S`):** copies crisp full-res `1080×2340` frame straight into OS clipboard in `~7 ms`
  * **Pro AI Studio Drawer (`Tab`) — 3 Segmented Tabs (`Vitals` · `Inspect` · `Live`):**
    * **1-Click `Copy AI Review` CTA:** captures full Markdown diagnostic packet (App/Game Mode, `gfxinfo` Jank/p95, `meminfo` PSS/Graphics, Thermal, PID-filtered `logcat`, deterministic UX & WCAG contrast audit + saved PNG path) ready to paste (`Ctrl+V`) into Claude / Codex / Antigravity
    * **1-Click `Motion 2×2` Storyboard:** captures 4 timestamped live frames (`0ms..+960ms`) into one 2×2 contact sheet directly in clipboard — ideal for games & animations
    * **`Vitals`:** live FPS sparkline chart, Jank% / RAM PSS / p95 frame tiles, crash & jank health pills
    * **`Inspect`:** UI X-Ray (`Alt+X`), **Game Coordinate Grid (`Alt+G`, `A1..D8`)**, interactive UX Audit list (click any issue to spotlight it directly on the live phone screen!)
    * **`Live`:** foreground PID-filtered `logcat` (`E/W` / `All` + 1-click Copy) + compact AI Action Timeline
  * **Optional `--web` mode:** `droidagent mirror --web` serves the browser HUD for remote SSH/CI sessions
* **Native Rust MCP Server (`droidagent mcp` — 23 tools):** zero Python required. Flagship **`android_diagnose`** gives AI agents the complete picture for *"check my app / game and tell me what to fix & improve"* in ONE call (auto Game/Canvas vs Compose/Views/Flutter mode, `gfxinfo` + `meminfo` + thermal, PID-filtered `logcat`, deterministic UX & WCAG contrast audit, inline JPEG with auto coordinate grid in Game mode, plus optional 2×2 Motion Storyboard), alongside `android_motion_storyboard`, `android_logcat`, `android_perf_vitals`, `android_ux_audit`, `android_observe`, semantic actions (`android_tap_element`, `android_type_into`, `android_wait_for`, `android_handle_dialog`), `policy.toml` guardrails, and `android_save_clip`.

---

## Real Benchmarks (Samsung Galaxy S23, `1080×2340`, USB, Windows 11 + RTX 2060)

| Metric | Stock `adb` | `scrcpy.exe` (FFmpeg + SDL2) | **`droidagent` 2.2 (Zero-Copy GPU)** |
|---|---:|---:|---:|
| **Distribution** | CLI only | Exe + 12+ external DLLs | **Single `9.2 MB` binary (`0` external DLLs)** |
| **Live Video Mirror CPU (TikTok 1080×2340)** | N/A | `5.0%` CPU | **`2.66–2.89%` CPU** (GPU NVDEC active!) |
| **Static Screen Mirror CPU** | N/A | `~2–3%` CPU | **`0.48%` CPU** |
| **1-Click Clipboard Screenshot (`Ctrl+S`)** | Manual `screencap` | Manual snipping tool | **`7.0 ms` direct to OS clipboard** |
| **Warm UI tree (`ui.dump`)** | `2,210.0 ms` | N/A | **`4.5–4.9 ms`** (~450× faster than `adb`) |
| **Full-res JPEG from live H.264** | `1,236.9 ms` (`2.24 MB` PNG) | N/A | **`9.7–15.8 ms`** (`~60–72 KB` JPEG) |
| **Save last 30s H.264 clip** | `scrcpy --record` + `ffmpeg` | File record | **`0.13–0.32 ms`** (from RAM ring buffer) |

---

## Quick Start

```bash
# 1. Check adb, connected devices & embedded 23.8 KB server JAR
droidagent doctor

# 2. Launch native GPU mirror (zero browser, zero DLLs!)
droidagent mirror

# 3. Optional remote web mirror (for SSH / browser)
droidagent mirror --web

# 4. Run live latency & H.264 benchmark
droidagent bench
```

### Mirror Shortcuts
* **Left-click & drag:** live multi-point touch / smooth 60 FPS scrolling
* **Right-click:** Android Back | **Middle-click:** Android Home | **Wheel:** native `ACTION_SCROLL`
* **`Ctrl+S` (or Camera icon in hover dock):** copy full-res Android screenshot straight to OS clipboard (`Ctrl+V` in any chat!)
* **`Ctrl+V`:** paste clipboard text directly into the phone
* **`Alt+X`:** toggle UI X-Ray (`Alt+Click` copies MCP selector)
* **`Alt+G`:** toggle Game Coordinate Grid (`A1..D8` pixel overlay)
* **`Alt+B`:** toggle Samsung Galaxy Titanium phone frame vs 100% edge-to-edge
* **`Alt+T`:** pin window Always on Top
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
cargo build --release      # outputs single ~9.2 MB binary: target/release/droidagent.exe
```

## License
Apache-2.0
