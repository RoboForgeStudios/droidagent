"""Cross-platform 1-command builder for droidagent-server.jar (javac + d8, no Gradle!)."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parent
SRC_DIR = ROOT / "src"
BUILD_DIR = ROOT / "build"
CLASSES_DIR = BUILD_DIR / "classes"
OUT_JAR = ROOT.parent / "droidagent" / "assets" / "droidagent-server.jar"


def find_sdk_root() -> Path:
    for env in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        val = os.environ.get(env)
        if val and Path(val).is_dir():
            return Path(val)
    local = Path(os.environ.get("LOCALAPPDATA", "")) / "Android" / "Sdk"
    if local.is_dir():
        return local
    home = Path.home()
    for p in (home / "Android" / "Sdk", home / "Library" / "Android" / "sdk"):
        if p.is_dir():
            return p
    raise FileNotFoundError("Android SDK not found. Set ANDROID_HOME.")


def pick_latest_subdir(parent: Path, prefix: str = "") -> Path:
    if not parent.is_dir():
        raise FileNotFoundError(f"Directory not found: {parent}")
    items = [p for p in parent.iterdir() if p.is_dir() and p.name.startswith(prefix)]
    if not items:
        raise FileNotFoundError(f"No matching entries in {parent}")
    def ver_key(p: Path):
        raw = p.name[len(prefix):]
        parts = []
        for tok in raw.split("."):
            try:
                parts.append(int(tok))
            except ValueError:
                parts.append(0)
        return parts
    items.sort(key=ver_key)
    return items[-1]


def find_tool(name: str, extra_dir: Path) -> str:
    for cand in (name, f"{name}.bat", f"{name}.exe", f"{name}.cmd"):
        p = extra_dir / cand
        if p.is_file():
            return str(p)
        found = shutil.which(cand)
        if found:
            return found
    raise FileNotFoundError(f"Tool not found: {name}")


def main() -> int:
    sdk = find_sdk_root()
    platform_dir = pick_latest_subdir(sdk / "platforms", "android-")
    # Prefer a stable numeric API platform (e.g. android-36/37) with android.jar
    android_jar = platform_dir / "android.jar"
    if not android_jar.is_file():
        raise FileNotFoundError(f"Missing {android_jar}")

    build_tools = pick_latest_subdir(sdk / "build-tools")
    javac = shutil.which("javac")
    if not javac:
        raise FileNotFoundError("javac not found in PATH (install JDK 17+).")
    d8 = find_tool("d8", build_tools)

    print(f"SDK platform : {platform_dir.name}")
    print(f"Build-tools  : {build_tools.name}")
    print(f"javac        : {javac}")
    print(f"d8           : {d8}")

    if BUILD_DIR.exists():
        shutil.rmtree(BUILD_DIR)
    CLASSES_DIR.mkdir(parents=True, exist_ok=True)
    OUT_JAR.parent.mkdir(parents=True, exist_ok=True)

    sources = sorted(str(p) for p in SRC_DIR.rglob("*.java"))
    if not sources:
        raise RuntimeError(f"No Java sources under {SRC_DIR}")

    javac_cmd = [
        javac,
        "--release", "11",
        "-Xlint:none",
        "-cp", str(android_jar),
        "-d", str(CLASSES_DIR),
        *sources,
    ]
    print(f"Compiling {len(sources)} Java files...")
    subprocess.run(javac_cmd, check=True)

    class_files = sorted(str(p) for p in CLASSES_DIR.rglob("*.class"))
    dex_dir = BUILD_DIR / "dex"
    dex_dir.mkdir(parents=True, exist_ok=True)

    d8_cmd = [
        d8,
        "--min-api", "26",
        "--lib", str(android_jar),
        "--output", str(dex_dir),
        *class_files,
    ]
    print("Dexing with d8...")
    subprocess.run(d8_cmd, check=True)

    dex_file = dex_dir / "classes.dex"
    if not dex_file.is_file():
        raise RuntimeError("d8 did not emit classes.dex")

    # Package as minimal uncompressed-friendly jar so app_process loads it directly
    with zipfile.ZipFile(OUT_JAR, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.write(dex_file, "classes.dex")

    print(f"Built {OUT_JAR} ({OUT_JAR.stat().st_size:,} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
