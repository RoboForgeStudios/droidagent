# AGENTS.md: AI Coding Agent Guide for `droidagent`

Read this file first when modifying or extending `droidagent`. For complete user/tool reference, read **[docs/FEATURES.md](docs/FEATURES.md)**. For wire protocols, threading diagrams, and extension cookbooks, read **[HANDOFF.md](HANDOFF.md)**.

---

## Project Snapshot

- **What:** Standalone native Rust executable (`~9.2 MB`), zero-external-DLL GPU Android mirror, floating Phone Silhouette, engineering Inspector, and 32-tool stdio MCP server (`v1.2.1`).
- **Stack:** Rust (`eframe`/`glow` OpenGL 3.3, `tokio` 2-worker runtime, Windows D3D11 Media Foundation + `WGL_NV_DX_interop2`, cross-platform `openh264 0.9`, `axum` optional web mode) + embedded `26 KB` Java/DEX on-device server (`assets/droidagent-server.jar`).
- **Targets:** Windows x64, macOS arm64/x64, Linux x64 (X11 & Wayland).

## Build & Verify Commands

```bash
# Check / test / release build (Rust only — server DEX is prebuilt in assets/)
cargo check
cargo test
cargo build --release

# Rebuild embedded Android DEX server (ONLY when editing server/src/**)
python server/build.py

# Live device checks (requires connected ADB device)
./target/release/droidagent doctor
./target/release/droidagent bench
DROIDAGENT_DEBUG_DEC=1 ./target/release/droidagent mirror
DROIDAGENT_SW_DECODE=1 ./target/release/droidagent mirror
```

## Key File Map

- `src/main.rs` — CLI (`mirror`, `mcp`, `devices`, `doctor`, `bench`), 2-worker Tokio runtime.
- `src/adb.rs` — `adb` lookup, `pkill` stale server, DEX push, `app_process` launch, dual `adb forward`.
- `src/control.rs` — `AgentRuntime`, NDJSON RPC client, fire-and-forget live touch/scroll, policy & human pause gates.
- `src/video.rs` — Binary H.264 demuxer, 30s RAM ring buffer, decode thread (backlog drop-to-keyframe), JPEG/Grid/Motion 2×2.
- `src/decoder/` — `H264Decoder` trait (`mod.rs`), Windows D3D11 NVDEC (`mf_win.rs` + `d3d11_share.rs`), cross-platform fallback (`openh264_sw.rs`).
- `src/yuv_gl.rs` — OpenGL 3.3 shader (`u_mode`: `0`=I420, `1`=NV12, `2`=Zero-copy VRAM via `WGL_NV_DX_interop2`) + SDF rounded OLED corners.
- `src/native_mirror.rs` - Transparent frameless window, floating toolbar, Phone Silhouette, 3-tab Inspector (`Vitals`, `Audit`, `Logs`), Drag-and-Drop media overlay/progress toast, and `Clip` UTF-8 clipboard button.
- `src/diagnostics.rs` - Batched `adb shell` telemetry (`gfxinfo`, `meminfo`, thermal, PID `logcat`), `AppMode` detection (incl. R8 Compose), UX & WCAG contrast auditor.
- `src/mcp.rs` - 32-tool stdio JSON-RPC 2.0 MCP server with auto-reconnect.
- `src/policy.rs` - Package allow/deny/confirm wildcards + sliding-window RPM rate limiter.
- `server/src/dev/droidagent/*.java` - On-device `MediaCodec` H.264 streamer, warm Z-order `UiAutomation`, `InputManagerGlobal` injector, and `IClipboard` UTF-8 setter.

## Non-Negotiable Invariants (DO NOT BREAK)

1. **Zero external runtime DLLs:** Never add runtime dependencies on FFmpeg, SDL2, Python, or Node.
2. **Never break Windows DXVA/NVDEC:** Keep `AVCProfileMain` + `AVCLevel51` + `KEY_MAX_B_FRAMES=0` in `VideoStreamer.java` and `CODECAPI_AVDecVideoAcceleration_H264=1` + `MF_MT_INTERLACE_MODE=Progressive` in `mf_win.rs` (Unconstrained Baseline or Level 4.2 silently falls back to CPU decode).
3. **Crop coded macroblocks:** Always apply `MF_MT_MINIMUM_DISPLAY_APERTURE` via `VideoProcessorSetStreamSourceRect` (`1088` -> `1080` prevents the 8 px green right stripe).
4. **Prevent NVIDIA WGL freeze:** Always copy `vp_tex -> rgba_tex` via `CopyResource` + `Flush()`, register with `WGL_ACCESS_READ_WRITE_NV` (never `READ_ONLY`), and call `gl.flush()` before `wglDXUnlockObjectsNV`.
5. **No COM leaks:** Always `ManuallyDrop::take` `MFT_OUTPUT_DATA_BUFFER::pSample` and `D3D11_VIDEO_PROCESSOR_STREAM::pInputSurface`.
6. **Zero-copy hot path:** Never call `readback_rgba()` per frame during mirroring; only on user/MCP capture demand.
7. **`openh264 0.9` safety:** Never set `DecoderConfig::num_threads`; always keep `.flush_after_decode(Flush::NoFlush)`.
8. **Transparent `egui` hygiene:** Keep `clear_color -> [0.0; 4]`, `.show_separator_line(false)` on panels, `gl.blend_func_separate(SRC_ALPHA, ONE_MINUS_SRC_ALPHA, ONE, ONE_MINUS_SRC_ALPHA)`, and never use `Color32::from_rgba_premultiplied(255, 255, 255, low_alpha)`.
9. **Linux CI builds:** Keep `features = ["default_fonts", "glow", "x11", "wayland"]` on `eframe` in `Cargo.toml`.
10. **Commit privacy & DEX sync:** Never commit device serials, local absolute paths, or usernames. Whenever editing `server/src/**`, rebuild and commit `assets/droidagent-server.jar`.
11. **MCP `stdio` isolation:** Every `Command::new` (`adb`, browser spawns) MUST set `.stdin(Stdio::null())` (plus `"-n"` on `adb shell` for `app_process`) so child processes never steal JSON-RPC requests from `droidagent mcp`'s `stdin` or corrupt `stdout`.
