# -*- coding: utf-8 -*-
"""Build and package the Rust WeReadWorker into release-fresh\\WeReadWorker.

Replaces packaging/WeReadWorker.spec (PyInstaller). The GUI finds the worker at
`{app}\\WeReadWorker\\WeReadWorker.exe` (or `exe_dir/../WeReadWorker/...`), and
the worker finds the Lua plugin at `kindle_data/03_插件源码与解压文件/weread.koplugin`
relative to itself — no Python runtime or plugin env var needed.

Usage:
    python src/tools/package_worker.py [--skip-build]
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
CRATE = ROOT / "src" / "rust-worker"


def cargo_target_dir() -> Path:
    """ASCII-only target dir: the repo lives under a Chinese path (各类), which
    breaks MinGW dlltool when GNU Rust is used to link Windows import libs."""
    override = os.environ.get("WEREAD_CARGO_TARGET_DIR", "").strip()
    if override:
        return Path(override)
    if os.name == "nt":
        base = os.environ.get("LOCALAPPDATA") or os.environ.get("TEMP") or str(Path.home())
        return Path(base) / "WeReadWorker-build" / "target"
    return CRATE / "target"


TARGET_DIR = cargo_target_dir()
RELEASE_EXE = TARGET_DIR / "release" / "weread-worker.exe"
DIST = ROOT / "release-fresh" / "WeReadWorker"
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


def find_plugin_dir() -> Path:
    candidates = []
    env_root = os.environ.get("WEREAD_KINDLE_ROOT")
    if env_root:
        candidates.append(Path(env_root) / "03_插件源码与解压文件" / "weread.koplugin")
    candidates.append(ROOT.parent / "Kindle" / "03_插件源码与解压文件" / "weread.koplugin")
    for c in candidates:
        if c.is_dir():
            return c
    raise SystemExit(
        "plugin dir not found. Expected <各类>/Kindle/03_插件源码与解压文件/weread.koplugin; "
        "set WEREAD_KINDLE_ROOT if you moved it.")


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def build() -> None:
    env = dict(os.environ)
    for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        env.pop(key, None)
    cargo = shutil.which("cargo") or shutil.which("cargo.exe")
    if not cargo:
        raise SystemExit("cargo not found on PATH")
    if os.name == "nt" and not shutil.which("make", path=env.get("PATH", "")):
        for folder in (r"C:\msys64\usr\bin", r"C:\msys64\ucrt64\bin", r"C:\msys64\mingw64\bin"):
            if Path(folder, "make.exe").is_file():
                env["PATH"] = folder + os.pathsep + env.get("PATH", "")
                break
    env["CARGO_TARGET_DIR"] = str(TARGET_DIR)
    cmd = [cargo, "build", "--release", "--locked",
           "--manifest-path", str(CRATE / "Cargo.toml"),
           "--bin", "weread-worker"]
    if os.environ.get("WEREAD_CARGO_OFFLINE", "").strip() in ("1", "true", "yes"):
        cmd.append("--offline")
    subprocess.run(cmd, cwd=str(ROOT), env=env, check=True)


def main() -> int:
    skip_build = "--skip-build" in sys.argv[1:]
    if not skip_build:
        build()
    if not RELEASE_EXE.is_file():
        raise SystemExit(f"release binary missing: {RELEASE_EXE} (run without --skip-build)")
    plugin = find_plugin_dir()
    if DIST.exists():
        shutil.rmtree(DIST)
    DIST.mkdir(parents=True)
    target_exe = DIST / "WeReadWorker.exe"
    shutil.copy2(RELEASE_EXE, target_exe)
    dest_plugin = DIST / "kindle_data" / "03_插件源码与解压文件" / "weread.koplugin"
    shutil.copytree(plugin, dest_plugin)
    for name in ("LICENSE", "THIRD_PARTY_LICENSES.txt"):
        src = ROOT / name
        if src.is_file():
            shutil.copy2(src, DIST / name)
    manifest = {
        "product": "WeReadDownloader",
        "component": "WeReadWorker (Rust)",
        "version": app_version(),
        "executable": "WeReadWorker.exe",
        "sha256": sha256(target_exe),
        "size": target_exe.stat().st_size,
        "plugin_files": sum(1 for p in dest_plugin.rglob("*") if p.is_file()),
    }
    (DIST / "worker-manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"[package_worker] {DIST}")
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
