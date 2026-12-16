# -*- coding: utf-8 -*-
"""Build and package the Rust WeReadDesktop GUI into release-fresh\\WeReadDesktop.

Replaces the old PyInstaller packaging/WeReadDesktop.spec. The installer copies
release-fresh\\WeReadDesktop\\* to {app}\\WeReadDesktop and
release-fresh\\WeReadWorker\\* to {app}\\WeReadWorker; the GUI resolves the worker
from its sibling directory.

Usage:
    python src/tools/package_gui.py [--skip-build]
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "src" / "rust-gui"


def cargo_target_dir() -> Path:
    override = os.environ.get("WEREAD_GUI_TARGET_DIR", "").strip()
    if override:
        return Path(override)
    if os.name == "nt":
        base = os.environ.get("LOCALAPPDATA") or os.environ.get("TEMP") or str(Path.home())
        return Path(base) / "WeReadDesktop-build" / "target"
    return CRATE / "target"


TARGET_DIR = cargo_target_dir()
RELEASE_EXE = TARGET_DIR / "release" / "WeReadDesktop.exe"
DIST = ROOT / "release-fresh" / "WeReadDesktop"
VERSION_FILE = ROOT / "src" / "weread" / "version.py"


def app_version() -> str:
    try:
        text = VERSION_FILE.read_text(encoding="utf-8")
        m = re.search(r'APP_VERSION\s*=\s*["\']([^"\']+)', text)
        if m:
            return m.group(1)
    except OSError:
        pass
    return "0.0.0"


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def build() -> None:
    env = dict(os.environ)
    cargo = shutil.which("cargo") or shutil.which("cargo.exe")
    if not cargo:
        raise SystemExit("cargo not found on PATH")
    env["CARGO_TARGET_DIR"] = str(TARGET_DIR)
    if os.name == "nt" and not shutil.which("gcc", path=env.get("PATH", "")):
        for folder in (r"C:\msys64\usr\bin", r"C:\msys64\mingw64\bin", r"C:\msys64\ucrt64\bin"):
            if Path(folder, "gcc.exe").is_file():
                env["PATH"] = folder + os.pathsep + env.get("PATH", "")
                break
    cmd = [cargo, "build", "--release", "--manifest-path", str(CRATE / "Cargo.toml"),
           "--bin", "WeReadDesktop"]
    extra = os.environ.get("WEREAD_CARGO_ARGS", "").strip()
    if extra:
        cmd.extend(extra.split())
    elif os.environ.get("WEREAD_CARGO_OFFLINE", "").strip() in ("1", "true", "yes"):
        cmd.append("--offline")
    subprocess.run(cmd, cwd=str(CRATE), env=env, check=True)


def main() -> int:
    skip_build = "--skip-build" in sys.argv[1:]
    if not skip_build:
        build()
    exe_name = "WeReadDesktop.exe" if os.name == "nt" else "WeReadDesktop"
    release_exe = TARGET_DIR / "release" / exe_name
    if not release_exe.is_file():
        raise SystemExit(f"release binary missing: {release_exe} (run without --skip-build)")
    if DIST.exists():
        shutil.rmtree(DIST)
    DIST.mkdir(parents=True)
    target_exe = DIST / exe_name
    shutil.copy2(release_exe, target_exe)
    manifest = {
        "product": "WeReadDownloader",
        "component": "WeReadDesktop (Rust GUI)",
        "version": app_version(),
        "executable": exe_name,
        "sha256": sha256(target_exe),
        "size": target_exe.stat().st_size,
    }
    (DIST / "gui-manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"[package_gui] {DIST}")
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
