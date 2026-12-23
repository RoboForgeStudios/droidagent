"""Built-in zero-dependency Web Mirror & Agent HUD server (cross-platform!)."""

from __future__ import annotations

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import threading
import time
from typing import Any
from urllib.parse import urlparse
import webbrowser

from .client import DroidAgent

_UI_HTML = (Path(__file__).resolve().parent / "mirror_ui.html").read_text(encoding="utf-8")


class WebMirrorServer:
    """Serves live MJPEG mirror, Ghost Cursor events, UI overlay & Human Takeover controls."""

    def __init__(
        self,
        agent: DroidAgent,
        *,
        host: str = "127.0.0.1",
        port: int = 8765,
        fps: float = 10.0,
        quality: int = 65,
        max_size: int = 720,
    ):
        self.agent = agent
        self.host = host
        self.port = int(port)
        self.fps = max(1.0, min(30.0, float(fps)))
        self.quality = int(quality)
        self.max_size = int(max_size)
        self._httpd: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self._pump_thread: threading.Thread | None = None
        self._stop = threading.Event()

    @property
    def url(self) -> str:
        return f"http://{self.host}:{self.port}"

    def _capture_loop(self) -> None:
        interval = 1.0 / self.fps
        while not self._stop.is_set():
            t0 = time.monotonic()
            try:
                self.agent.grab_frame(quality=self.quality, max_size=self.max_size)
            except Exception:
                time.sleep(0.25)
                continue
            elapsed = time.monotonic() - t0
            rem = interval - elapsed
            if rem > 0:
                self._stop.wait(rem)

    def _make_handler(self):
        mirror = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return

            def _send_json(self, obj: dict[str, Any], code: int = 200) -> None:
                body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def _read_json(self) -> dict[str, Any]:
                length = int(self.headers.get("Content-Length", "0"))
                if length <= 0:
                    return {}
                raw = self.rfile.read(length)
                return json.loads(raw.decode("utf-8"))

            def do_GET(self) -> None:  # noqa: N802
                path = urlparse(self.path).path
                if path == "/" or path == "/index.html":
                    body = _UI_HTML.encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return

                if path == "/frame.jpg":
                    jpeg = mirror.agent.last_frame_jpeg
                    if not jpeg:
                        try:
                            _, jpeg = mirror.agent.grab_frame(quality=mirror.quality, max_size=mirror.max_size)
                        except Exception:
                            self.send_response(503)
                            self.end_headers()
                            return
                    self.send_response(200)
                    self.send_header("Content-Type", "image/jpeg")
                    self.send_header("Content-Length", str(len(jpeg)))
                    self.send_header("Cache-Control", "no-store")
                    self.end_headers()
                    self.wfile.write(jpeg)
                    return

                if path == "/stream.mjpeg":
                    self.send_response(200)
                    self.send_header("Content-Type", "multipart/x-mixed-replace; boundary=frame")
                    self.send_header("Cache-Control", "no-store")
                    self.end_headers()
                    last_fid = None
                    try:
                        while not mirror._stop.is_set():
                            jpeg = mirror.agent.last_frame_jpeg
                            fid = mirror.agent.last_frame_meta.get("frame_id")
                            if jpeg and fid != last_fid:
                                last_fid = fid
                                self.wfile.write(
                                    b"--frame\r\nContent-Type: image/jpeg\r\n"
                                    + f"Content-Length: {len(jpeg)}\r\n\r\n".encode("ascii")
                                    + jpeg
                                    + b"\r\n"
                                )
                                self.wfile.flush()
                            time.sleep(0.03)
                    except (BrokenPipeError, ConnectionResetError, OSError):
                        return
                    return

                if path == "/api/state":
                    meta = dict(mirror.agent.last_frame_meta)
                    ui = mirror.agent.last_ui_tree
                    self._send_json({
                        "ok": True,
                        "serial": mirror.agent.serial,
                        "display_id": mirror.agent.display_id,
                        "paused": mirror.agent.paused,
                        "device_width": meta.get("device_width") or meta.get("width") or 1080,
                        "device_height": meta.get("device_height") or meta.get("height") or 2340,
                        "frame_id": meta.get("frame_id", 0),
                        "capture_ms": meta.get("elapsed_ms", meta.get("capture_ms", 0)),
                        "pkg": ui.get("pkg", ""),
                        "compose_hint": ui.get("compose_hint"),
                        "ui_nodes": ui.get("nodes", []),
                        "events": list(mirror.agent.events)[-30:],
                    })
                    return

                self.send_response(404)
                self.end_headers()

            def do_POST(self) -> None:  # noqa: N802
                path = urlparse(self.path).path
                try:
                    data = self._read_json()
                    if path == "/api/tap":
                        res = mirror.agent.tap(int(data["x"]), int(data["y"]), from_human=True)
                        self._send_json(res)
                    elif path == "/api/swipe":
                        res = mirror.agent.swipe(
                            int(data["x1"]), int(data["y1"]),
                            int(data["x2"]), int(data["y2"]),
                            duration_ms=int(data.get("duration_ms", 280)),
                            from_human=True,
                        )
                        self._send_json(res)
                    elif path == "/api/key":
                        res = mirror.agent.press_key(data["key"], from_human=True)
                        self._send_json(res)
                    elif path == "/api/text":
                        res = mirror.agent.input_text(str(data.get("text", "")), clear=bool(data.get("clear", False)), from_human=True)
                        self._send_json(res)
                    elif path == "/api/pause":
                        self._send_json(mirror.agent.pause(reason="human_takeover"))
                    elif path == "/api/resume":
                        self._send_json(mirror.agent.resume())
                    elif path == "/api/ui":
                        tree = mirror.agent.ui_dump()
                        self._send_json({"ok": True, "ui_tree": tree})
                    elif path == "/api/handle_dialog":
                        res = mirror.agent.handle_dialog(str(data.get("action", "allow")))
                        self._send_json(res)
                    else:
                        self._send_json({"ok": False, "error": "NOT_FOUND"}, 404)
                except Exception as e:
                    self._send_json({"ok": False, "error": str(e)}, 500)

        return Handler

    def start(self, *, open_browser: bool = False) -> str:
        if self._httpd is not None:
            return self.url
        self._stop.clear()
        self._httpd = ThreadingHTTPServer((self.host, self.port), self._make_handler())
        self.port = int(self._httpd.server_address[1])
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)
        self._thread.start()
        self._pump_thread = threading.Thread(target=self._capture_loop, daemon=True)
        self._pump_thread.start()
        if open_browser:
            webbrowser.open(self.url)
        return self.url

    def stop(self) -> None:
        self._stop.set()
        if self._httpd is not None:
            try:
                self._httpd.shutdown()
                self._httpd.server_close()
            except Exception:
                pass
            self._httpd = None
