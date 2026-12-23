# Using `droidagent` with Google ARTEMIS

Drop-in `BaseDeviceDriver` (`ARTEMIS_DRIVER=droidagent`) that accelerates **Google ARTEMIS** device perception and input without modifying any of ARTEMIS's LLM orchestration, Planner/Operator/Checker logic, or Flash/Pro loops.

---

## Why Pair `droidagent` with ARTEMIS?

Stock ARTEMIS uses `adb screencap -p` + `uiautomator dump` (or a separate Accessibility Helper APK) on every step. On a real phone, that adds **~1.5–3.4 seconds** and **~2 MB PNGs** per observation.

Swapping in `DroidAgentDriver` replaces only the low-level transport with a persistent `droidagent mcp` binary (`0` external DLLs, `0` helper APKs, `0` extra `pip` packages) and keeps automatic fallback to `AndroidAdbDriver`:

### Live Benchmarks (Samsung Galaxy S23, `1080×2340`, USB)

| Metric | Stock `AndroidAdbDriver` | **`DroidAgentDriver` (`ARTEMIS_DRIVER=droidagent`)** | Speedup / Reduction |
|---|---:|---:|---:|
| One-time `connect()` | `31.1 ms` | `1,312 ms` *(amortized on step 1)* | Pays off on step #1 |
| Warmup `get_screen_data()` | `1,499 ms` | **`57.2 ms`** | **26× faster** |
| Average `get_screen_data()` | `1,548 ms` | **`18.6 ms`** *(range `16–23 ms`)* | **83× faster** |
| Screenshot payload | `1,996 KB` (PNG) | **`24–75 KB`** (inline JPEG) | **~80× smaller** |
| UI elements (without Helper APK) | `0` | **Full Z-order UI tree** *(modal dialogs isolated)* | Works out of the box |
| `press_key(BACK)` | `~180 ms` | **`10.6 ms`** | **~17× faster** |

**Extra benefits you get automatically:**
- **Z-order Compose Dialog / Paywall isolation** (topmost modal dialog hides occluded Activity nodes underneath).
- **Smart foreground settle on `launch_app`** (waits until the target app's UI tree actually renders instead of fixed sleeps).
- **Unicode text input** via `ACTION_SET_TEXT` (non-ASCII characters work reliably, unlike `adb shell input text`).
- **Auto-reconnect** if USB flickers or the on-device server restarts.
- **Package guardrails** (`DROIDAGENT_DENY_PACKAGES` / `DROIDAGENT_ALLOW_PACKAGES`) enforced even during autonomous runs.

---

## Setup (2 Minutes)

### 1. Install `droidagent` Binary
Download the standalone binary for your OS from [**GitHub Releases**](https://github.com/RoboForgeStudios/droidagent/releases) and place it in your `PATH` (or in `%LOCALAPPDATA%\droidagent\droidagent.exe` on Windows / `~/.local/bin/droidagent` on macOS & Linux), or point `DROIDAGENT_BIN` to it.

### 2. Copy the Driver into Your ARTEMIS Checkout
Copy [`droidagent_driver.py`](droidagent_driver.py) into:
```text
<artemis-repo>/artemis/drivers/android/droidagent_driver.py
```

### 3. Register It in `artemis/drivers/factory.py`
Inside `create_driver(ctx)` in `artemis/drivers/factory.py`, add:

```python
    driver_name = os.environ.get("ARTEMIS_DRIVER", "").strip().lower()
    if driver_name == "droidagent":
        from artemis.drivers.android.droidagent_driver import DroidAgentDriver

        logger.info("Using DroidAgentDriver (droidagent mcp) with ADB fallback")
        return DroidAgentDriver(
            device_id=ctx.device.device_id,
            adb_client=ctx.adb_client,
            ui_adb_client=getattr(ctx, "ui_adb_client", None),
            width=ctx.device.device_width,
            height=ctx.device.device_height,
        )
```

### 4. Enable in `.env` (or Shell)
Add to your ARTEMIS `.env` file (ARTEMIS loads `.env` automatically for CLI, UI, Flash, Pro, and MCP runs):

```env
ARTEMIS_DRIVER=droidagent
DROIDAGENT_DENY_PACKAGES=com.bank.*,com.android.vending

# Optional: explicit binary path if not in PATH or default install location
# DROIDAGENT_BIN=/path/to/droidagent

# Optional: strict allowlist restricting ARTEMIS to only your test apps
# DROIDAGENT_ALLOW_PACKAGES=com.yourcompany.*

# Optional: open live mirror window attached to the ARTEMIS session
# DROIDAGENT_OPEN_MIRROR=1
```

Or enable for a single command:
```bash
# macOS / Linux
ARTEMIS_DRIVER=droidagent artemis run "Open Settings and check Wi-Fi"

# Windows PowerShell
$env:ARTEMIS_DRIVER = "droidagent"; artemis run "Open Settings and check Wi-Fi"
```

---

## Notes & Troubleshooting

- **Fallback safety:** If `droidagent` is not found or fails to start, `DroidAgentDriver` logs a warning and falls back cleanly to stock `AndroidAdbDriver`. Set `ARTEMIS_DRIVER=adb` anytime to revert explicitly.
- **Avoid concurrent sessions on the same device:** Because Android allows only one active `UiAutomation` slot per device, avoid driving the exact same phone simultaneously with both ARTEMIS (`ARTEMIS_DRIVER=droidagent`) and a separate direct `droidagent mcp` IDE session at the same moment.
- **Bonus methods on `DroidAgentDriver`:** Custom ARTEMIS tools or scripts can also call `await driver.diagnose()`, `await driver.handle_dialog()`, and `await driver.save_clip(path, seconds=15)` directly.
