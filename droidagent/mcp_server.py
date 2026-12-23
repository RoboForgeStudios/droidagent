"""Zero-dependency MCP server (stdio JSON-RPC 2.0) for droidagent v2.

Highlights over v1:
- Returns INLINE base64 JPEG (`type: "image"`) directly to the AI (no local file read required!)
- High-level semantic tools (`android_tap_element`, `android_type_into`, `android_wait_for`,
  `android_handle_dialog`, `android_compose_audit`)
- Built-in live Web Mirror (`android_open_mirror`) — works on Windows, macOS & Linux
- Optional native 120 FPS mirror via official untouched `scrcpy`
"""

from __future__ import annotations

import base64
import json
import os
import sys
import traceback
from typing import Any

from .adb_transport import list_devices, spawn_official_scrcpy
from .client import AgentError, DroidAgent
from .policy import Policy
from .web_mirror import WebMirrorServer

TOOLS: list[dict[str, Any]] = [
    {
        "name": "android_observe",
        "description": "Capture the current Android screen as an INLINE JPEG image plus compact UI tree (with Compose testTag hints and frame_id). Supports isolated display_id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "settle_quiet_ms": {"type": "integer", "default": 0, "description": "Optional quiet wait before capture (0 for fastest)."},
                "quality": {"type": "integer", "default": 70},
                "max_size": {"type": "integer", "default": 960},
                "max_nodes": {"type": "integer", "default": 250},
                "include_ui": {"type": "boolean", "default": True},
                "include_image": {"type": "boolean", "default": True, "description": "Return inline JPEG image block."},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_tap_element",
        "description": "PREFERRED over pixel coordinates! Semantically finds a visible UI element by text, contentDescription, resource_id/testTag, or class and taps its center on-device.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string"},
                "desc": {"type": "string"},
                "rid": {"type": "string", "description": "Short resource-id or Compose testTag."},
                "cls": {"type": "string"},
                "exact": {"type": "boolean", "default": False},
                "clickable_only": {"type": "boolean", "default": False},
                "index": {"type": "integer", "default": 0},
                "timeout_ms": {"type": "integer", "default": 2500},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_type_into",
        "description": "Set text atomically on an editable field matched by rid/desc/text (or focused field) via ACTION_SET_TEXT with key-event fallback.",
        "inputSchema": {
            "type": "object",
            "required": ["value"],
            "properties": {
                "value": {"type": "string"},
                "rid": {"type": "string"},
                "desc": {"type": "string"},
                "text": {"type": "string"},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_wait_for",
        "description": "Wait until an element matching text/rid/desc appears (replaces blind sleep!).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string"},
                "rid": {"type": "string"},
                "desc": {"type": "string"},
                "timeout_ms": {"type": "integer", "default": 8000},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_handle_dialog",
        "description": "Detect and safely handle common Android permission/alert dialogs (Allow / While using / Don't allow / Cancel / OK) in EN and RU.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["allow", "deny", "dismiss"], "default": "allow"},
                "tap": {"type": "boolean", "default": True},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_assert_state",
        "description": "Deterministic verifier checking real foreground package, visible text, or resource_id/testTag.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "expect_package": {"type": "string"},
                "expect_text": {"type": "string"},
                "expect_rid": {"type": "string"},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_compose_audit",
        "description": "Audit the current screen's AI-testability (checks resource_ids / Jetpack Compose testTagsAsResourceId exposure and returns fix guidance).",
        "inputSchema": {"type": "object", "properties": {"display_id": {"type": "integer"}}},
    },
    {
        "name": "android_tap",
        "description": "Tap raw pixel coordinates (x, y). Prefer android_tap_element when the UI tree has text/desc/rid.",
        "inputSchema": {
            "type": "object",
            "required": ["x", "y"],
            "properties": {
                "x": {"type": "integer"},
                "y": {"type": "integer"},
                "duration_ms": {"type": "integer", "default": 40},
                "expect_frame_id": {"type": "integer"},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_swipe",
        "description": "Swipe from (x1, y1) to (x2, y2).",
        "inputSchema": {
            "type": "object",
            "required": ["x1", "y1", "x2", "y2"],
            "properties": {
                "x1": {"type": "integer"},
                "y1": {"type": "integer"},
                "x2": {"type": "integer"},
                "y2": {"type": "integer"},
                "duration_ms": {"type": "integer", "default": 300},
                "expect_frame_id": {"type": "integer"},
                "display_id": {"type": "integer"},
            },
        },
    },
    {
        "name": "android_type",
        "description": "Type or replace text in the currently focused input field.",
        "inputSchema": {
            "type": "object",
            "required": ["text"],
            "properties": {"text": {"type": "string"}, "clear": {"type": "boolean", "default": False}},
        },
    },
    {
        "name": "android_key",
        "description": "Press an Android key (home, back, enter, delete, app_switch, tab, escape, or numeric keycode).",
        "inputSchema": {
            "type": "object",
            "required": ["key"],
            "properties": {"key": {"type": ["string", "integer"]}},
        },
    },
    {
        "name": "android_launch_app",
        "description": "Launch an installed Android app by package name (enforced by allow/deny/confirm policy).",
        "inputSchema": {"type": "object", "required": ["package"], "properties": {"package": {"type": "string"}}},
    },
    {
        "name": "android_list_devices",
        "description": "List connected USB/Wi-Fi Android devices and emulators.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "android_open_mirror",
        "description": "Open a live mirror window with Ghost Cursor & Pause/Resume ('web' built-in cross-platform browser HUD, or 'scrcpy' official binary if installed).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "backend": {"type": "string", "enum": ["web", "scrcpy"], "default": "web"},
                "port": {"type": "integer", "default": 8765},
                "open_browser": {"type": "boolean", "default": True},
            },
        },
    },
    {
        "name": "android_pause",
        "description": "Pause agent input actions (Human Takeover).",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "android_resume",
        "description": "Resume agent input actions after human pause.",
        "inputSchema": {"type": "object", "properties": {}},
    },
]

_agent: DroidAgent | None = None
_mirror: WebMirrorServer | None = None


def _build_policy() -> Policy:
    policy_path = os.environ.get("DROIDAGENT_POLICY")
    if policy_path:
        return Policy.from_toml(policy_path)
    return Policy.from_env(
        allow=os.environ.get("DROIDAGENT_ALLOW_PACKAGES"),
        deny=os.environ.get("DROIDAGENT_DENY_PACKAGES"),
        confirm=os.environ.get("DROIDAGENT_CONFIRM_PACKAGES"),
        max_rpm=int(os.environ.get("DROIDAGENT_MAX_RPM", "0")),
    )


def get_agent() -> DroidAgent:
    global _agent
    if _agent is None:
        _agent = DroidAgent(
            serial=os.environ.get("DROIDAGENT_SERIAL") or None,
            display_id=int(os.environ.get("DROIDAGENT_DISPLAY_ID", "0")),
            policy=_build_policy(),
        )
        _agent.connect()
        if os.environ.get("DROIDAGENT_WEB_MIRROR") == "1":
            global _mirror
            _mirror = WebMirrorServer(_agent, port=int(os.environ.get("DROIDAGENT_MIRROR_PORT", "8765")))
            _mirror.start(open_browser=False)
    return _agent


def _dispatch(name: str, args: dict[str, Any]) -> list[dict[str, Any]]:
    if name == "android_list_devices":
        return [{"type": "text", "text": json.dumps({"devices": list_devices()}, ensure_ascii=False)}]

    a = get_agent()

    if name == "android_observe":
        obs = a.observe(
            settle_quiet_ms=int(args.get("settle_quiet_ms", 0)),
            quality=int(args.get("quality", 70)),
            max_size=int(args.get("max_size", 960)),
            max_nodes=int(args.get("max_nodes", 250)),
            include_ui=bool(args.get("include_ui", True)),
            display_id=args.get("display_id"),
        )
        meta = {k: v for k, v in obs.items() if k != "image_bytes"}
        meta["screenshot_bytes"] = len(obs["image_bytes"])
        content: list[dict[str, Any]] = [
            {"type": "text", "text": json.dumps(meta, ensure_ascii=False)},
        ]
        if args.get("include_image", True) and obs["image_bytes"]:
            content.append({
                "type": "image",
                "data": base64.b64encode(obs["image_bytes"]).decode("ascii"),
                "mimeType": "image/jpeg",
            })
        return content

    if name == "android_tap_element":
        res = a.tap_element(
            text=str(args.get("text", "")),
            desc=str(args.get("desc", "")),
            rid=str(args.get("rid", "")),
            cls=str(args.get("cls", "")),
            exact=bool(args.get("exact", False)),
            clickable_only=bool(args.get("clickable_only", False)),
            index=int(args.get("index", 0)),
            timeout_ms=int(args.get("timeout_ms", 2500)),
            display_id=args.get("display_id"),
        )
    elif name == "android_type_into":
        res = a.type_into(
            str(args["value"]),
            rid=str(args.get("rid", "")),
            desc=str(args.get("desc", "")),
            text=str(args.get("text", "")),
            display_id=args.get("display_id"),
        )
    elif name == "android_wait_for":
        res = a.wait_for(
            text=str(args.get("text", "")),
            rid=str(args.get("rid", "")),
            desc=str(args.get("desc", "")),
            timeout_ms=int(args.get("timeout_ms", 8000)),
            display_id=args.get("display_id"),
        )
    elif name == "android_handle_dialog":
        res = a.handle_dialog(
            str(args.get("action", "allow")),
            tap=bool(args.get("tap", True)),
            display_id=args.get("display_id"),
        )
    elif name == "android_assert_state":
        res = a.assert_state(
            expect_package=args.get("expect_package"),
            expect_text=args.get("expect_text"),
            expect_rid=args.get("expect_rid"),
            display_id=args.get("display_id"),
        )
    elif name == "android_compose_audit":
        res = a.compose_audit(display_id=args.get("display_id"))
    elif name == "android_tap":
        res = a.tap(
            int(args["x"]), int(args["y"]),
            duration_ms=int(args.get("duration_ms", 40)),
            expect_frame_id=args.get("expect_frame_id"),
            display_id=args.get("display_id"),
        )
    elif name == "android_swipe":
        res = a.swipe(
            int(args["x1"]), int(args["y1"]),
            int(args["x2"]), int(args["y2"]),
            duration_ms=int(args.get("duration_ms", 300)),
            expect_frame_id=args.get("expect_frame_id"),
            display_id=args.get("display_id"),
        )
    elif name == "android_type":
        res = a.input_text(str(args["text"]), clear=bool(args.get("clear", False)))
    elif name == "android_key":
        res = a.press_key(args["key"])
    elif name == "android_launch_app":
        res = a.launch_app(str(args["package"]))
    elif name == "android_open_mirror":
        backend = str(args.get("backend", "web"))
        if backend == "scrcpy":
            spawn_official_scrcpy(a.serial)
            res = {"ok": True, "backend": "scrcpy", "serial": a.serial}
        else:
            global _mirror
            if _mirror is None:
                _mirror = WebMirrorServer(a, port=int(args.get("port", 8765)))
            url = _mirror.start(open_browser=bool(args.get("open_browser", True)))
            res = {"ok": True, "backend": "web", "url": url}
    elif name == "android_pause":
        res = a.pause()
    elif name == "android_resume":
        res = a.resume()
    else:
        raise ValueError(f"Unknown tool: {name}")

    return [{"type": "text", "text": json.dumps(res, ensure_ascii=False)}]


def _send(msg: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _handle(req: dict[str, Any]) -> None:
    req_id = req.get("id")
    if req_id is None:
        return
    method = req.get("method")
    params = req.get("params") or {}

    if method == "initialize":
        _send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "droidagent", "version": "0.1.0"},
            },
        })
        return
    if method == "tools/list":
        _send({"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}})
        return
    if method == "tools/call":
        try:
            content = _dispatch(params.get("name", ""), params.get("arguments") or {})
            _send({"jsonrpc": "2.0", "id": req_id, "result": {"content": content, "isError": False}})
        except AgentError as e:
            _send({
                "jsonrpc": "2.0", "id": req_id,
                "result": {"content": [{"type": "text", "text": json.dumps(e.response, ensure_ascii=False)}], "isError": True},
            })
        except Exception as e:
            sys.stderr.write(traceback.format_exc())
            sys.stderr.flush()
            _send({
                "jsonrpc": "2.0", "id": req_id,
                "result": {"content": [{"type": "text", "text": str(e)}], "isError": True},
            })
        return
    if method == "ping":
        _send({"jsonrpc": "2.0", "id": req_id, "result": {}})
        return
    _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"Method not found: {method}"}})


def run_mcp_stdio() -> None:
    try:
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            _handle(json.loads(line))
    finally:
        if _mirror is not None:
            _mirror.stop()
        if _agent is not None:
            _agent.close()


if __name__ == "__main__":
    run_mcp_stdio()
