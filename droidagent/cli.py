"""Unified 1-command CLI for droidagent v2."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import subprocess
import sys
import time

from .adb_transport import (
    PACKAGE_ASSET_JAR,
    find_adb,
    find_scrcpy,
    list_devices,
    spawn_official_scrcpy,
)
from .client import DroidAgent
from .mcp_server import run_mcp_stdio
from .policy import Policy
from .web_mirror import WebMirrorServer


def cmd_doctor(_: argparse.Namespace) -> int:
    print(f"Python       : {sys.version.split()[0]}")
    try:
        adb = find_adb()
        print(f"adb          : {adb}")
        devs = list_devices(adb)
        print(f"Devices      : {len(devs)} ({', '.join(d['serial'] + '[' + d['kind'] + ':' + d['state'] + ']' for d in devs) or 'none'})")
    except Exception as e:
        print(f"adb          : MISSING ({e})")
    print(f"Server JAR   : {PACKAGE_ASSET_JAR} ({PACKAGE_ASSET_JAR.stat().st_size:,} B)" if PACKAGE_ASSET_JAR.is_file() else "Server JAR   : MISSING (run `droidagent build-server`)")
    scrcpy = find_scrcpy()
    print(f"scrcpy (opt) : {scrcpy or 'not in PATH (built-in Web Mirror still works!)'}")
    return 0


def cmd_devices(_: argparse.Namespace) -> int:
    print(json.dumps(list_devices(), indent=2, ensure_ascii=False))
    return 0


def cmd_mirror(args: argparse.Namespace) -> int:
    if args.backend == "scrcpy":
        proc = spawn_official_scrcpy(args.serial)
        print(f"Launched official scrcpy mirror (pid={proc.pid})")
        return proc.wait()

    policy = Policy.from_toml(args.policy) if args.policy else Policy()
    with DroidAgent(serial=args.serial, display_id=args.display_id, policy=policy) as agent:
        mirror = WebMirrorServer(agent, host=args.host, port=args.port, fps=args.fps, quality=args.quality)
        url = mirror.start(open_browser=not args.no_browser)
        print(f"droidagent Web Mirror live at {url} (serial={agent.serial}, display_id={agent.display_id})")
        print("Press Ctrl+C to stop.")
        try:
            while True:
                time.sleep(1.0)
        except KeyboardInterrupt:
            mirror.stop()
    return 0


def cmd_build_server(_: argparse.Namespace) -> int:
    script = Path(__file__).resolve().parent.parent / "server" / "build.py"
    return subprocess.call([sys.executable, str(script)])


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="droidagent", description="Lightweight AI agent runtime & Web Mirror for Android")
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("mcp", help="Run stdio MCP server").set_defaults(func=lambda _: (run_mcp_stdio(), 0)[1])
    sub.add_parser("doctor", help="Check toolchain, adb, devices & server JAR").set_defaults(func=cmd_doctor)
    sub.add_parser("devices", help="List USB/Wi-Fi devices and emulators").set_defaults(func=cmd_devices)
    sub.add_parser("build-server", help="Build 19 KB droidagent-server.jar with javac + d8").set_defaults(func=cmd_build_server)

    p_mir = sub.add_parser("mirror", help="Open live mirror (built-in Web HUD or official scrcpy)")
    p_mir.add_argument("--backend", choices=["web", "scrcpy"], default="web")
    p_mir.add_argument("--serial", default=None)
    p_mir.add_argument("--display-id", type=int, default=0)
    p_mir.add_argument("--host", default="127.0.0.1")
    p_mir.add_argument("--port", type=int, default=8765)
    p_mir.add_argument("--fps", type=float, default=10.0)
    p_mir.add_argument("--quality", type=int, default=65)
    p_mir.add_argument("--policy", default=None)
    p_mir.add_argument("--no-browser", action="store_true")
    p_mir.set_defaults(func=cmd_mirror)

    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main())
