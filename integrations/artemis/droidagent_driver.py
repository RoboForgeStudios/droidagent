# Copyright 2026 RoboForgeStudios
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""Drop-in high-speed Android device driver for Google ARTEMIS backed by `droidagent mcp`.

Replaces slow `adb screencap` (~1.5s, ~2 MB PNG) and `uiautomator dump` (~2.2s)
with a persistent `droidagent` session:
- ~18ms full `get_screen_data()` (~83x faster) with ~24-75 KB inline JPEG (~80x smaller)
- ~4.5ms warm Z-order UiAutomation (with modal Compose Dialog/Paywall occlusion filtering)
- Smart foreground settle on `launch_app`, Unicode `ACTION_SET_TEXT` typing, auto-reconnect
- Zero FFmpeg/SDL DLLs, zero helper APK, zero extra Python packages.

Enable via:
    ARTEMIS_DRIVER=droidagent
Optional env vars:
    DROIDAGENT_BIN              Explicit path to droidagent / droidagent.exe
    DROIDAGENT_DISPLAY_ID       Target display ID (default 0)
    DROIDAGENT_ALLOW_PACKAGES   Comma-separated package allowlist
    DROIDAGENT_DENY_PACKAGES    Comma-separated package denylist
    DROIDAGENT_POLICY           Path to policy.toml
    DROIDAGENT_OPEN_MIRROR=1    Open live mirror window attached to the session
"""

from __future__ import annotations

import asyncio
import base64
import json
import os
from pathlib import Path
import shutil
import subprocess
import threading
from typing import Any

from adbutils import AdbClient
from artemis.drivers.android.adb_driver import ANDROID_KEYCODE_MAP, AndroidAdbDriver
from artemis.drivers.base import KeyCode, ScreenData
from artemis.utils.ui_filter import filter_ui_hierarchy
from third_party.mobile_use.utils.logger import get_logger

logger = get_logger(__name__)


def find_droidagent_binary() -> str:
    """Locate the standalone `droidagent` executable."""
    env_bin = os.environ.get("DROIDAGENT_BIN", "").strip()
    if env_bin and os.path.isfile(env_bin):
        return env_bin

    for name in ("droidagent.exe", "droidagent"):
        found = shutil.which(name)
        if found:
            return found

    candidates: list[Path] = []
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        candidates.append(Path(local_app_data) / "droidagent" / "droidagent.exe")
    home = Path.home()
    candidates.extend(
        [
            home / ".local" / "bin" / "droidagent",
            home / "bin" / "droidagent",
            Path("/usr/local/bin/droidagent"),
            Path("/opt/homebrew/bin/droidagent"),
        ]
    )
    for cand in candidates:
        if cand.is_file():
            return str(cand)

    raise FileNotFoundError(
        "droidagent binary not found. Download from "
        "https://github.com/RoboForgeStudios/droidagent/releases "
        "or set DROIDAGENT_BIN=/path/to/droidagent"
    )


def _compact_nodes_to_elements(nodes: list[Any]) -> list[dict[str, Any]]:
    """Convert droidagent compact array nodes into ARTEMIS element dicts.

    Input format per node:
        [idx, text, desc, resource_id, class_short, [x1, y1, x2, y2], flags]
    """
    elements: list[dict[str, Any]] = []
    for n in nodes:
        if not isinstance(n, list) or len(n) < 7:
            continue
        _, text, desc, rid, cls_name, bounds, flags = n[:7]
        if not isinstance(bounds, list) or len(bounds) != 4:
            continue
        x1, y1, x2, y2 = (int(v) for v in bounds)
        flags_i = int(flags)
        elements.append(
            {
                "text": text or "",
                "content_description": desc or "",
                "content-desc": desc or "",
                "resource_id": rid or "",
                "resource-id": rid or "",
                "class": cls_name or "",
                "bounds": f"[{x1},{y1},{x2},{y2}]",
                "parsed_bounds": {"left": x1, "top": y1, "right": x2, "bottom": y2},
                "center": [(x1 + x2) // 2, (y1 + y2) // 2],
                "clickable": bool(flags_i & 1),
                "scrollable": bool(flags_i & 2),
                "editable": bool(flags_i & 4),
                "checkable": bool(flags_i & 8),
                "checked": bool(flags_i & 16),
                "focused": bool(flags_i & 32),
                "enabled": bool(flags_i & 64),
            }
        )
    return elements


class _DroidAgentMcpClient:
    """Minimal zero-dependency stdio JSON-RPC 2.0 client for `droidagent mcp`."""

    def __init__(self, binary: str, serial: str) -> None:
        self.binary = binary
        self.serial = serial
        self._proc: subprocess.Popen[bytes] | None = None
        self._req_id = 0
        self._io_lock = threading.Lock()

    def start(self) -> dict[str, Any]:
        with self._io_lock:
            if self._proc is not None and self._proc.poll() is None:
                return {}
            env = os.environ.copy()
            if self.serial:
                env["DROIDAGENT_SERIAL"] = self.serial
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
            self._proc = subprocess.Popen(
                [self.binary, "mcp"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                env=env,
                creationflags=creationflags,
            )
            return self._rpc_locked(
                "initialize",
                {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "artemis", "version": "1.0"},
                },
            )

    def _rpc_locked(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        proc = self._proc
        if proc is None or proc.poll() is not None or proc.stdin is None or proc.stdout is None:
            raise RuntimeError("droidagent mcp process is not running")
        self._req_id += 1
        payload = json.dumps(
            {"jsonrpc": "2.0", "id": self._req_id, "method": method, "params": params},
            separators=(",", ":"),
        ).encode("utf-8") + b"\n"
        proc.stdin.write(payload)
        proc.stdin.flush()

        line = proc.stdout.readline()
        if not line:
            raise RuntimeError(f"droidagent mcp closed stdout (exit={proc.poll()})")
        msg = json.loads(line.decode("utf-8"))
        if "error" in msg:
            raise RuntimeError(f"MCP error: {msg['error']}")
        return msg.get("result") or {}

    def call_tool(self, name: str, arguments: dict[str, Any] | None = None) -> tuple[dict[str, Any], bytes | None]:
        with self._io_lock:
            res = self._rpc_locked("tools/call", {"name": name, "arguments": arguments or {}})
        blocks = res.get("content") or []
        text_data: dict[str, Any] = {}
        img_bytes: bytes | None = None
        for blk in blocks:
            btype = blk.get("type")
            if btype == "text" and not text_data:
                raw_txt = blk.get("text") or ""
                if res.get("isError"):
                    raise RuntimeError(f"{name} failed: {raw_txt}")
                try:
                    parsed = json.loads(raw_txt)
                    text_data = parsed if isinstance(parsed, dict) else {"value": parsed}
                except json.JSONDecodeError:
                    text_data = {"text": raw_txt}
            elif btype == "image" and img_bytes is None:
                b64 = blk.get("data") or ""
                if b64:
                    img_bytes = base64.b64decode(b64)
        if res.get("isError"):
            raise RuntimeError(f"{name} failed: {text_data}")
        return text_data, img_bytes

    def close(self) -> None:
        with self._io_lock:
            proc = self._proc
            self._proc = None
            if proc is not None:
                try:
                    if proc.stdin:
                        proc.stdin.close()
                except Exception:
                    pass
                try:
                    proc.terminate()
                    proc.wait(timeout=3)
                except Exception:
                    try:
                        proc.kill()
                    except Exception:
                        pass


class DroidAgentDriver(AndroidAdbDriver):
    """Zero-DLL high-speed Android driver powered by `droidagent mcp` with ADB fallback."""

    def __init__(
        self,
        device_id: str,
        adb_client: AdbClient,
        ui_adb_client: Any = None,
        width: int = 1080,
        height: int = 2400,
    ):
        super().__init__(
            device_id=device_id,
            adb_client=adb_client,
            ui_adb_client=ui_adb_client,
            width=width,
            height=height,
        )
        self._client: _DroidAgentMcpClient | None = None
        self._connect_failed: bool = False
        self._last_frame_id: int | None = None
        self._lock = asyncio.Lock()

    def _ensure_client_sync(self) -> _DroidAgentMcpClient:
        if self._client is not None:
            return self._client
        binary = find_droidagent_binary()
        client = _DroidAgentMcpClient(binary=binary, serial=self._device_id)
        init_info = client.start()
        info, _ = client.call_tool("android_device_info", {})
        if info.get("width"):
            self._width = int(info["width"])
        if info.get("height"):
            self._height = int(info["height"])
        self._client = client
        self._connect_failed = False
        srv = (init_info.get("serverInfo") or {}).get("version", "unknown")
        logger.info(
            f"[DroidAgentDriver] Connected to {self._device_id} "
            f"({self._width}x{self._height}) via droidagent v{srv} ({binary})"
        )
        if os.environ.get("DROIDAGENT_OPEN_MIRROR") == "1":
            try:
                client.call_tool("android_open_mirror", {})
            except Exception as e:
                logger.warning(f"[DroidAgentDriver] android_open_mirror failed: {e}")
        return client

    async def _get_client_lazy(self) -> _DroidAgentMcpClient | None:
        """Return active droidagent client, lazily connecting if connect() was not called yet."""
        if self._client is not None:
            return self._client
        if self._connect_failed:
            return None
        try:
            return await asyncio.to_thread(self._ensure_client_sync)
        except Exception as e:
            self._connect_failed = True
            logger.warning(
                f"[DroidAgentDriver] Failed to start droidagent ({e}); falling back to ADB"
            )
            return None

    async def connect(self) -> None:
        await super().connect()
        async with self._lock:
            self._connect_failed = False
            await self._get_client_lazy()

    async def disconnect(self) -> None:
        async with self._lock:
            if self._client is not None:
                try:
                    await asyncio.to_thread(self._client.close)
                except Exception:
                    pass
                self._client = None
            self._connect_failed = False
        await super().disconnect()

    async def get_screen_data(self, skip_settling: bool = False) -> ScreenData:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    quiet_ms = 0 if skip_settling else 120
                    summary, img_bytes = await asyncio.to_thread(
                        client.call_tool,
                        "android_observe",
                        {
                            "settle_quiet_ms": quiet_ms,
                            "quality": 80,
                            "max_size": 1080,
                            "max_nodes": 300,
                            "include_ui": True,
                            "include_image": True,
                        },
                    )
                    if img_bytes:
                        self._last_frame_id = summary.get("frame_id")
                        w = int(summary.get("width") or self._width)
                        h = int(summary.get("height") or self._height)
                        self._width, self._height = w, h

                        ui_tree = summary.get("ui_tree") or {}
                        raw_elements = _compact_nodes_to_elements(ui_tree.get("nodes", []))
                        clean_elements = filter_ui_hierarchy(
                            raw_elements, screen_width=w, screen_height=h
                        )

                        return ScreenData(
                            screenshot_bytes=img_bytes,
                            screenshot_base64=base64.b64encode(img_bytes).decode("utf-8"),
                            ui_hierarchy_xml=None,
                            ui_elements=clean_elements,
                            width=w,
                            height=h,
                            platform="android",
                        )
                except Exception as e:
                    logger.warning(f"[DroidAgentDriver] observe failed ({e}), falling back to ADB")
        return await super().get_screen_data(skip_settling=skip_settling)

    async def tap(
        self,
        x: int,
        y: int,
        duration_ms: int = 100,
        times: int = 1,
        delay_ms: int = 100,
    ) -> bool:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    count = max(1, int(times))
                    for i in range(count):
                        await asyncio.to_thread(
                            client.call_tool,
                            "android_tap",
                            {"x": int(x), "y": int(y), "duration_ms": int(duration_ms)},
                        )
                        if i + 1 < count and delay_ms > 0:
                            await asyncio.sleep(delay_ms / 1000.0)
                    return True
                except Exception as e:
                    logger.warning(f"[DroidAgentDriver] tap failed ({e}), falling back to ADB")
        return await super().tap(x, y, duration_ms=duration_ms, times=times, delay_ms=delay_ms)

    async def long_press(self, x: int, y: int, duration_ms: int = 1000) -> bool:
        return await self.tap(x=x, y=y, duration_ms=duration_ms, times=1)

    async def swipe(
        self,
        start_x: int,
        start_y: int,
        end_x: int,
        end_y: int,
        duration_ms: int = 800,
    ) -> bool:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    await asyncio.to_thread(
                        client.call_tool,
                        "android_swipe",
                        {
                            "x1": int(start_x),
                            "y1": int(start_y),
                            "x2": int(end_x),
                            "y2": int(end_y),
                            "duration_ms": int(duration_ms),
                        },
                    )
                    return True
                except Exception as e:
                    logger.warning(f"[DroidAgentDriver] swipe failed ({e}), falling back to ADB")
        return await super().swipe(start_x, start_y, end_x, end_y, duration_ms=duration_ms)

    async def input_text(self, text: str, clear_existing: bool = True) -> bool:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    norm = text.replace(r"\r\n", "\n").replace(r"\n", "\n").replace(r"\r", "\n")
                    await asyncio.to_thread(
                        client.call_tool,
                        "android_type",
                        {"text": norm, "clear": bool(clear_existing)},
                    )
                    return True
                except Exception as e:
                    logger.warning(f"[DroidAgentDriver] input_text failed ({e}), falling back to ADB")
        return await super().input_text(text, clear_existing=clear_existing)

    async def press_key(self, key: KeyCode | str | int) -> bool:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    key_val: int | str = key
                    if isinstance(key, KeyCode):
                        key_val = key.value
                    elif isinstance(key, str):
                        key_name = key.lower().replace("keycode.", "")
                        key_val = ANDROID_KEYCODE_MAP.get(key_name, key_name)
                    await asyncio.to_thread(
                        client.call_tool,
                        "android_key",
                        {"key": key_val},
                    )
                    return True
                except Exception as e:
                    logger.warning(f"[DroidAgentDriver] press_key failed ({e}), falling back to ADB")
        return await super().press_key(key)

    async def launch_app(self, package_name: str) -> bool:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    res, _ = await asyncio.to_thread(
                        client.call_tool,
                        "android_launch_app",
                        {"package": package_name, "wait_ready_ms": 2500},
                    )
                    return bool(res.get("ok", True))
                except Exception as e:
                    logger.warning(f"[DroidAgentDriver] launch_app failed ({e}), falling back to ADB")
        return await super().launch_app(package_name)

    async def get_current_package(self) -> str | None:
        async with self._lock:
            client = await self._get_client_lazy()
            if client is not None:
                try:
                    summary, _ = await asyncio.to_thread(
                        client.call_tool,
                        "android_observe",
                        {"include_ui": True, "include_image": False, "max_nodes": 12},
                    )
                    pkg = (summary.get("ui_tree") or {}).get("pkg")
                    if pkg:
                        return str(pkg)
                except Exception as e:
                    logger.debug(f"[DroidAgentDriver] get_current_package fallback: {e}")
        return await super().get_current_package()

    # ---- Bonus droidagent capabilities accessible to ARTEMIS extensions ----

    async def diagnose(
        self,
        package: str | None = None,
        include_image: bool = True,
        include_motion: bool = False,
    ) -> tuple[dict[str, Any], bytes | None]:
        """Run flagship 1-call `android_diagnose` (vitals + logcat + UX audit + inline JPEG)."""
        async with self._lock:
            client = await self._get_client_lazy()
            if client is None:
                raise RuntimeError("droidagent client unavailable")
            args: dict[str, Any] = {
                "include_image": include_image,
                "include_motion": include_motion,
            }
            if package:
                args["package"] = package
            return await asyncio.to_thread(client.call_tool, "android_diagnose", args)

    async def handle_dialog(self, action: str = "allow", tap: bool = True) -> dict[str, Any]:
        """Detect and handle Android permission/alert dialogs (EN/RU)."""
        async with self._lock:
            client = await self._get_client_lazy()
            if client is None:
                raise RuntimeError("droidagent client unavailable")
            res, _ = await asyncio.to_thread(
                client.call_tool,
                "android_handle_dialog",
                {"action": action, "tap": tap},
            )
            return res

    async def save_clip(self, path: str, seconds: int = 15) -> dict[str, Any]:
        """Dump last N seconds of raw H.264 video from droidagent RAM ring buffer (<1ms)."""
        async with self._lock:
            client = await self._get_client_lazy()
            if client is None:
                raise RuntimeError("droidagent client unavailable")
            res, _ = await asyncio.to_thread(
                client.call_tool,
                "android_save_clip",
                {"path": path, "seconds": seconds},
            )
            return res
