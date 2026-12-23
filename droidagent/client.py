"""Thread-safe zero-dependency SDK client for droidagent v2."""

from __future__ import annotations

from collections import deque
import json
import socket
import subprocess
import threading
import time
from typing import Any

from .adb_transport import (
    launch_app_via_adb,
    push_and_start_server,
)
from .policy import Policy

KEY_MAP = {
    "home": 3,
    "back": 4,
    "call": 5,
    "end_call": 6,
    "up": 19,
    "down": 20,
    "left": 21,
    "right": 22,
    "center": 23,
    "volume_up": 24,
    "volume_down": 25,
    "power": 26,
    "enter": 66,
    "delete": 67,
    "tab": 61,
    "space": 62,
    "escape": 111,
    "app_switch": 187,
    "paste": 279,
}


class AgentError(RuntimeError):
    """Raised when droidagent-server or policy rejects an action."""

    def __init__(self, code: str, response: dict[str, Any] | None = None):
        self.code = code
        self.response = response or {"ok": False, "error": code}
        super().__init__(f"{code}: {self.response}")


class DroidAgent:
    """Thread-safe client managing the 19 KB on-device server, policy & live HUD state."""

    def __init__(
        self,
        *,
        serial: str | None = None,
        display_id: int = 0,
        policy: Policy | None = None,
        timeout: float = 12.0,
    ):
        self.requested_serial = serial
        self.display_id = int(display_id)
        self.policy = policy or Policy()
        self._timeout = timeout

        self._lock = threading.RLock()
        self._next_id = 1
        self._buf = b""
        self._sock: socket.socket | None = None
        self._proc: subprocess.Popen[str] | None = None
        self._adb: str = ""
        self.serial: str = ""
        self._port: int = 0
        self._socket_name: str = ""

        # Shared state for live Web Mirror HUD
        self.paused = False
        self.last_frame_jpeg: bytes = b""
        self.last_frame_meta: dict[str, Any] = {}
        self.last_ui_tree: dict[str, Any] = {}
        self.events: deque[dict[str, Any]] = deque(maxlen=120)
        self._hud_event_seq = 0

    def connect(self) -> dict[str, Any]:
        with self._lock:
            proc, serial, port, sock_name, adb = push_and_start_server(self.requested_serial)
            self._proc = proc
            self.serial = serial
            self._port = port
            self._socket_name = sock_name
            self._adb = adb
            self._open_socket()
            info = self.device_info()
            self._emit("connected", {"serial": self.serial, "model": info.get("model", "")})
            return info

    def _open_socket(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
        s = socket.create_connection(("127.0.0.1", self._port), timeout=self._timeout)
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        s.settimeout(self._timeout)
        self._sock = s
        self._buf = b""

    def _emit(self, kind: str, data: dict[str, Any]) -> None:
        self._hud_event_seq += 1
        self.events.append({
            "seq": self._hud_event_seq,
            "ts": round(time.time(), 3),
            "type": kind,
            **data,
        })

    def _read_line(self) -> dict[str, Any]:
        assert self._sock is not None
        while True:
            idx = self._buf.find(b"\n")
            if idx != -1:
                raw = self._buf[:idx]
                self._buf = self._buf[idx + 1 :]
                return json.loads(raw.decode("utf-8"))
            chunk = self._sock.recv(65536)
            if not chunk:
                raise ConnectionError("droidagent-server closed connection")
            self._buf += chunk

    def _read_exact(self, n: int) -> bytes:
        assert self._sock is not None
        while len(self._buf) < n:
            chunk = self._sock.recv(65536)
            if not chunk:
                raise ConnectionError("droidagent-server closed during binary read")
            self._buf += chunk
        out = self._buf[:n]
        self._buf = self._buf[n:]
        return out

    def _call(
        self,
        cmd: str,
        *,
        display_id: int | None = None,
        read_binary: bool = False,
        raise_on_error: bool = True,
        _retry: bool = True,
        **kwargs: Any,
    ) -> tuple[dict[str, Any], bytes]:
        with self._lock:
            if self._sock is None:
                self.connect()
            cid = self._next_id
            self._next_id += 1
            payload = {
                "id": cid,
                "cmd": cmd,
                "display_id": self.display_id if display_id is None else int(display_id),
                **kwargs,
            }
            raw_req = (json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8")
            try:
                assert self._sock is not None
                self._sock.sendall(raw_req)
                resp = self._read_line()
                blen = int(resp.get("binary_len") or 0)
                data = self._read_exact(blen) if (blen > 0 and read_binary) else (
                    self._read_exact(blen) if blen > 0 else b""
                )
            except (ConnectionError, OSError):
                if not _retry:
                    raise
                if self._proc is not None and self._proc.poll() is not None:
                    self.connect()
                else:
                    subprocess.run(
                        [self._adb, "-s", self.serial, "forward",
                         f"tcp:{self._port}", f"localabstract:{self._socket_name}"],
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                    )
                    self._open_socket()
                return self._call(
                    cmd,
                    display_id=display_id,
                    read_binary=read_binary,
                    raise_on_error=raise_on_error,
                    _retry=False,
                    **kwargs,
                )

            if raise_on_error and not resp.get("ok"):
                raise AgentError(resp.get("error", "UNKNOWN"), resp)
            return resp, data

    def _guard_input(self, *, from_human: bool = False) -> None:
        if from_human:
            return
        if self.paused:
            raise AgentError("PAUSED_BY_HUMAN", {"ok": False, "error": "PAUSED_BY_HUMAN"})
        if not self.policy.check_rate_limit():
            raise AgentError("RATE_LIMITED", {"ok": False, "error": "RATE_LIMITED"})

    # --- State & HUD controls ---

    def pause(self, reason: str = "manual") -> dict[str, Any]:
        with self._lock:
            self.paused = True
            self._emit("paused", {"reason": reason})
            return {"ok": True, "paused": True, "reason": reason}

    def resume(self) -> dict[str, Any]:
        with self._lock:
            self.paused = False
            self._emit("resumed", {})
            return {"ok": True, "paused": False}

    # --- Core API ---

    def device_info(self) -> dict[str, Any]:
        resp, _ = self._call("device.info")
        resp["serial"] = self.serial
        resp["paused"] = self.paused
        resp["display_id"] = self.display_id
        return resp

    def grab_frame(self, *, quality: int = 80, max_size: int = 1080, display_id: int | None = None) -> tuple[dict[str, Any], bytes]:
        resp, jpeg = self._call("frame.grab", quality=quality, max_size=max_size, display_id=display_id, read_binary=True)
        with self._lock:
            self.last_frame_jpeg = jpeg
            self.last_frame_meta = resp
        return resp, jpeg

    def ui_dump(self, *, max_nodes: int = 250, max_depth: int = 25, display_id: int | None = None) -> dict[str, Any]:
        resp, raw = self._call("ui.dump", max_nodes=max_nodes, max_depth=max_depth, display_id=display_id, read_binary=True)
        tree = json.loads(raw.decode("utf-8")) if raw else {"nodes": []}
        with self._lock:
            self.last_ui_tree = tree
        return tree

    def observe(
        self,
        *,
        settle_quiet_ms: int = 0,
        quality: int = 75,
        max_size: int = 1080,
        max_nodes: int = 250,
        include_ui: bool = True,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        if settle_quiet_ms > 0:
            self.wait_stable(quiet_ms=settle_quiet_ms, timeout_ms=1500, display_id=display_id)
        resp, jpeg = self._call(
            "observe",
            quality=quality,
            max_size=max_size,
            max_nodes=max_nodes,
            include_ui=include_ui,
            display_id=display_id,
            read_binary=True,
        )
        ui_tree = resp.get("ui_tree") or {}
        with self._lock:
            self.last_frame_jpeg = jpeg
            self.last_frame_meta = {k: v for k, v in resp.items() if k != "ui_tree"}
            if include_ui:
                self.last_ui_tree = ui_tree
        return {
            "frame_id": resp.get("frame_id"),
            "width": resp.get("width"),
            "height": resp.get("height"),
            "device_width": resp.get("device_width"),
            "device_height": resp.get("device_height"),
            "changed_ratio": resp.get("changed_ratio"),
            "capture_ms": resp.get("capture_ms"),
            "image_bytes": jpeg,
            "ui_tree": ui_tree,
        }

    def wait_stable(self, *, quiet_ms: int = 150, timeout_ms: int = 2500, max_diff: float = 0.01, display_id: int | None = None) -> dict[str, Any]:
        resp, _ = self._call(
            "frame.wait_stable",
            quiet_ms=quiet_ms,
            timeout_ms=timeout_ms,
            max_diff=max_diff,
            display_id=display_id,
        )
        return resp

    # --- Low-level input ---

    def tap(
        self,
        x: int,
        y: int,
        *,
        duration_ms: int = 40,
        times: int = 1,
        expect_frame_id: int | None = None,
        from_human: bool = False,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        self._guard_input(from_human=from_human)
        kwargs: dict[str, Any] = {"x": int(x), "y": int(y), "duration_ms": int(duration_ms), "times": int(times)}
        if expect_frame_id is not None:
            kwargs["expect_frame_id"] = int(expect_frame_id)
        resp, _ = self._call("input.tap", display_id=display_id, **kwargs)
        with self._lock:
            self._emit("tap", {"x": int(x), "y": int(y), "source": "human" if from_human else "agent"})
        return resp

    def swipe(
        self,
        x1: int,
        y1: int,
        x2: int,
        y2: int,
        *,
        duration_ms: int = 300,
        expect_frame_id: int | None = None,
        from_human: bool = False,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        self._guard_input(from_human=from_human)
        kwargs: dict[str, Any] = {
            "x1": int(x1), "y1": int(y1), "x2": int(x2), "y2": int(y2), "duration_ms": int(duration_ms),
        }
        if expect_frame_id is not None:
            kwargs["expect_frame_id"] = int(expect_frame_id)
        resp, _ = self._call("input.swipe", display_id=display_id, **kwargs)
        with self._lock:
            self._emit("swipe", {
                "x1": int(x1), "y1": int(y1), "x2": int(x2), "y2": int(y2),
                "source": "human" if from_human else "agent",
            })
        return resp

    def press_key(self, key: str | int, *, from_human: bool = False, display_id: int | None = None) -> dict[str, Any]:
        self._guard_input(from_human=from_human)
        code = KEY_MAP[key.lower()] if isinstance(key, str) and key.lower() in KEY_MAP else int(key)
        resp, _ = self._call("input.key", keycode=code, display_id=display_id)
        with self._lock:
            self._emit("key", {"key": str(key), "keycode": code, "source": "human" if from_human else "agent"})
        return resp

    def input_text(self, text: str, *, clear: bool = False, from_human: bool = False, display_id: int | None = None) -> dict[str, Any]:
        self._guard_input(from_human=from_human)
        cmd = "input.replace_text" if clear else "input.text"
        resp, _ = self._call(cmd, text=text, clear=clear, display_id=display_id)
        with self._lock:
            self._emit("text", {"len": len(text), "clear": clear})
        return resp

    def launch_app(self, package: str) -> dict[str, Any]:
        verdict = self.policy.check_package(package)
        if verdict == "deny":
            raise AgentError("POLICY_DENIED", {"ok": False, "error": "POLICY_DENIED", "package": package})
        if verdict == "confirm":
            raise AgentError("CONFIRM_REQUIRED", {"ok": False, "error": "CONFIRM_REQUIRED", "package": package})
        ok = launch_app_via_adb(self._adb, self.serial, package)
        with self._lock:
            self._emit("launch", {"package": package, "ok": ok})
        return {"ok": ok, "package": package}

    # --- High-level SEMANTIC actions (solves brittle coordinate problem!) ---

    def find_elements(
        self,
        *,
        text: str = "",
        desc: str = "",
        rid: str = "",
        cls: str = "",
        exact: bool = False,
        clickable_only: bool = False,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        resp, _ = self._call(
            "node.find",
            text=text, desc=desc, rid=rid, cls=cls,
            exact=exact, clickable_only=clickable_only,
            display_id=display_id,
        )
        return resp

    def tap_element(
        self,
        *,
        text: str = "",
        desc: str = "",
        rid: str = "",
        cls: str = "",
        exact: bool = False,
        clickable_only: bool = False,
        index: int = 0,
        timeout_ms: int = 2000,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        self._guard_input()
        resp, _ = self._call(
            "node.tap",
            text=text, desc=desc, rid=rid, cls=cls,
            exact=exact, clickable_only=clickable_only,
            index=index, timeout_ms=timeout_ms,
            display_id=display_id,
        )
        with self._lock:
            self._emit("tap", {
                "x": resp.get("x"),
                "y": resp.get("y"),
                "label": text or desc or rid or cls,
                "source": "agent",
            })
        return resp

    def type_into(
        self,
        value: str,
        *,
        rid: str = "",
        desc: str = "",
        text: str = "",
        display_id: int | None = None,
    ) -> dict[str, Any]:
        self._guard_input()
        resp, _ = self._call("node.type", value=value, rid=rid, desc=desc, text=text, display_id=display_id)
        with self._lock:
            self._emit("text", {"target": rid or desc or text or "focused", "len": len(value)})
        return resp

    def handle_dialog(self, action: str = "allow", *, tap: bool = True, display_id: int | None = None) -> dict[str, Any]:
        if tap:
            self._guard_input()
        resp, _ = self._call("dialog.handle", action=action, tap=tap, display_id=display_id)
        if resp.get("tapped"):
            with self._lock:
                self._emit("dialog", {
                    "x": resp.get("center_x"),
                    "y": resp.get("center_y"),
                    "matched": resp.get("matched_text", ""),
                    "action": action,
                })
        return resp

    def wait_for(
        self,
        *,
        text: str = "",
        rid: str = "",
        desc: str = "",
        timeout_ms: int = 8000,
        poll_ms: int = 150,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_ms / 1000.0
        while time.monotonic() < deadline:
            res = self.find_elements(text=text, rid=rid, desc=desc, display_id=display_id)
            if res.get("count", 0) > 0:
                return {"ok": True, "found": True, **res}
            time.sleep(poll_ms / 1000.0)
        return {"ok": False, "found": False, "count": 0, "matches": []}

    def assert_state(
        self,
        *,
        expect_package: str | None = None,
        expect_text: str | None = None,
        expect_rid: str | None = None,
        display_id: int | None = None,
    ) -> dict[str, Any]:
        tree = self.ui_dump(display_id=display_id)
        pkg = tree.get("pkg", "")
        nodes = tree.get("nodes", [])
        checks: dict[str, bool] = {}
        if expect_package is not None:
            checks["package_match"] = pkg == expect_package
        if expect_text is not None:
            q = expect_text.lower()
            checks["text_present"] = any(
                q in str(n[1]).lower() or q in str(n[2]).lower() for n in nodes if len(n) >= 3
            )
        if expect_rid is not None:
            q = expect_rid.lower()
            checks["rid_present"] = any(q in str(n[3]).lower() for n in nodes if len(n) >= 4)
        return {
            "ok": all(checks.values()) if checks else True,
            "checks": checks,
            "package": pkg,
            "sparse": tree.get("sparse", False),
            "node_count": tree.get("count", 0),
            "compose_hint": tree.get("compose_hint"),
        }

    def compose_audit(self, *, display_id: int | None = None) -> dict[str, Any]:
        tree = self.ui_dump(display_id=display_id, max_nodes=400)
        nodes = tree.get("nodes", [])
        rid_count = int(tree.get("rid_count", 0))
        clickable = sum(1 for n in nodes if len(n) >= 7 and (int(n[6]) & 1))
        labeled = sum(1 for n in nodes if len(n) >= 4 and (n[1] or n[2] or n[3]))
        likely_compose = bool(tree.get("likely_compose"))
        return {
            "ok": True,
            "package": tree.get("pkg", ""),
            "node_count": len(nodes),
            "clickable_count": clickable,
            "labeled_count": labeled,
            "resource_id_count": rid_count,
            "likely_compose": likely_compose,
            "sparse_tree": bool(tree.get("sparse")),
            "recommendation": (
                "Add `Modifier.semantics { testTagsAsResourceId = true }` on root (and inside Dialog/ModalBottomSheet) "
                "+ `Modifier.testTag(\"...\")` on interactive composables for rock-solid AI selectors."
                if (likely_compose or rid_count == 0) and len(nodes) >= 3
                else "UI tree exposes resource IDs cleanly."
            ),
        }

    def close(self) -> None:
        with self._lock:
            if self._sock is not None:
                try:
                    self._sock.close()
                except OSError:
                    pass
                self._sock = None
            if self._adb and self.serial and self._port:
                subprocess.run(
                    [self._adb, "-s", self.serial, "forward", "--remove", f"tcp:{self._port}"],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                )
            if self._proc is not None:
                try:
                    self._proc.terminate()
                    self._proc.wait(timeout=2.0)
                except Exception:
                    try:
                        self._proc.kill()
                    except Exception:
                        pass
                self._proc = None

    def __enter__(self) -> "DroidAgent":
        self.connect()
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()
