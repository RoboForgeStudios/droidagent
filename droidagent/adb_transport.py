"""Cross-platform ADB discovery, device/emulator listing, and server launcher."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import time
from typing import Any

REMOTE_JAR_PATH = "/data/local/tmp/droidagent-server.jar"
PACKAGE_ASSET_JAR = Path(__file__).resolve().parent / "assets" / "droidagent-server.jar"
_READY_RE = re.compile(r"DROIDAGENT_READY\s+socket=(\S+)")


def find_adb() -> str:
    env_adb = os.environ.get("ADB_PATH")
    if env_adb and os.path.isfile(env_adb):
        return env_adb
    which = shutil.which("adb")
    if which:
        return which
    candidates = [
        Path(os.environ.get("LOCALAPPDATA", "")) / "Android" / "Sdk" / "platform-tools" / "adb.exe",
        Path(os.environ.get("ANDROID_HOME", "")) / "platform-tools" / ("adb.exe" if os.name == "nt" else "adb"),
        Path(os.environ.get("ANDROID_SDK_ROOT", "")) / "platform-tools" / ("adb.exe" if os.name == "nt" else "adb"),
        Path.home() / "Android" / "Sdk" / "platform-tools" / "adb",
        Path.home() / "Library" / "Android" / "sdk" / "platform-tools" / "adb",
    ]
    for c in candidates:
        if c.is_file():
            return str(c)
    raise FileNotFoundError(
        "adb not found. Install Android SDK platform-tools or set ADB_PATH."
    )


def find_scrcpy() -> str | None:
    """Locate official untouched `scrcpy` binary if user requests native 120fps mirror."""
    return shutil.which("scrcpy")


def _adb_base(adb: str, serial: str | None) -> list[str]:
    return [adb, "-s", serial] if serial else [adb]


def list_devices(adb: str | None = None) -> list[dict[str, Any]]:
    """Return connected physical devices & emulators."""
    adb_bin = adb or find_adb()
    out = subprocess.check_output(
        [adb_bin, "devices", "-l"], text=True, encoding="utf-8", errors="replace"
    )
    devices: list[dict[str, Any]] = []
    for line in out.splitlines()[1:]:
        line = line.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) < 2:
            continue
        serial, state = parts[0], parts[1]
        meta: dict[str, str] = {}
        for tok in parts[2:]:
            if ":" in tok:
                k, v = tok.split(":", 1)
                meta[k] = v
        is_emulator = serial.startswith("emulator-")
        devices.append({
            "serial": serial,
            "state": state,
            "kind": "emulator" if is_emulator else ("wifi" if ":" in serial else "usb"),
            "model": meta.get("model", ""),
            "product": meta.get("product", ""),
        })
    return devices


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def push_and_start_server(
    serial: str | None = None,
    *,
    jar_path: Path | None = None,
    socket_name: str | None = None,
    local_port: int | None = None,
    startup_timeout: float = 10.0,
) -> tuple[subprocess.Popen[str], str, int, str, str]:
    """Push 19 KB droidagent-server.jar, launch app_process, set up adb forward."""
    adb = find_adb()
    if serial is None:
        devs = [d for d in list_devices(adb) if d["state"] == "device"]
        if not devs:
            raise RuntimeError(
                "No authorized Android device or emulator found. Check `adb devices`."
            )
        serial = devs[0]["serial"]

    jar = jar_path or PACKAGE_ASSET_JAR
    if not jar.is_file():
        raise FileNotFoundError(
            f"Server JAR missing at {jar}. Run `python server/build.py` first."
        )

    base = _adb_base(adb, serial)
    subprocess.run(
        [*base, "push", str(jar), REMOTE_JAR_PATH],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )

    sock = socket_name or f"droidagent_{int(time.time() * 1000) % 1000000}"
    port = local_port or pick_free_port()

    proc = subprocess.Popen(
        [
            *base,
            "shell",
            f"CLASSPATH={REMOTE_JAR_PATH}",
            "app_process",
            "/",
            "dev.droidagent.Main",
            f"--socket={sock}",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )

    deadline = time.monotonic() + startup_timeout
    recent: list[str] = []
    assert proc.stdout is not None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(
                f"droidagent-server exited early (code={proc.returncode}):\n"
                + "\n".join(recent[-15:])
            )
        line = proc.stdout.readline()
        if not line:
            time.sleep(0.03)
            continue
        recent.append(line.rstrip())
        if _READY_RE.search(line):
            break
    else:
        proc.terminate()
        raise TimeoutError(
            "Timed out waiting for DROIDAGENT_READY:\n" + "\n".join(recent[-15:])
        )

    subprocess.run(
        [*base, "forward", f"tcp:{port}", f"localabstract:{sock}"],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    return proc, serial, port, sock, adb


def launch_app_via_adb(adb: str, serial: str, package: str) -> bool:
    """Launch an app cleanly using `monkey` (works even without knowing launcher activity)."""
    r = subprocess.run(
        [
            adb,
            "-s",
            serial,
            "shell",
            "monkey",
            "-p",
            package,
            "-c",
            "android.intent.category.LAUNCHER",
            "1",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return r.returncode == 0


def spawn_official_scrcpy(serial: str | None = None, extra_args: list[str] | None = None) -> subprocess.Popen[bytes]:
    """Optional native 120 FPS mirror using official untouched `scrcpy` (no fork required!)."""
    scrcpy = find_scrcpy()
    if not scrcpy:
        raise FileNotFoundError(
            "Official `scrcpy` not found in PATH. Use the built-in Web Mirror (`--backend web`) "
            "or install scrcpy from https://github.com/Genymobile/scrcpy."
        )
    cmd = [scrcpy]
    if serial:
        cmd += ["-s", serial]
    if extra_args:
        cmd += extra_args
    return subprocess.Popen(cmd)
