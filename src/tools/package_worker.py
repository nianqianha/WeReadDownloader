# -*- coding: utf-8 -*-
"""Build and package the Rust WeReadWorker into release-fresh\\WeReadWorker.

Replaces packaging/WeReadWorker.spec (PyInstaller). The GUI finds the worker at
`{app}\\WeReadWorker\\WeReadWorker.exe` (or `exe_dir/../WeReadWorker/...`), and
the worker finds the Lua plugin at `kindle_data/03_插件源码与解压文件/weread.koplugin`
relative to itself — no Python runtime or plugin env var needed.

Set WEREAD_PLUGIN_DIR to the plugin directory. An explicitly supplied
WEREAD_KINDLE_ROOT is also supported for compatibility.

Usage:
    python src/tools/package_worker.py [--skip-build]
"""
from __future__ import annotations

import os
import sys
from pathlib import Path

from package_gui import cargo_build, cargo_target_dir, package_component
from sync_version import sync
from verify_bundle import PLUGIN, WORKER, check_plugin, checked_stat

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "src" / "rust-worker"
TARGET_DIR = cargo_target_dir("WEREAD_CARGO_TARGET_DIR", WORKER, CRATE)
RELEASE_EXE = TARGET_DIR / "release" / "weread-worker.exe"
DIST = ROOT / "release-fresh" / WORKER


def find_plugin_dir() -> Path:
    variable = "WEREAD_PLUGIN_DIR" if "WEREAD_PLUGIN_DIR" in os.environ else "WEREAD_KINDLE_ROOT"
    value = os.environ.get(variable, "").strip()
    if not value:
        raise SystemExit(f"{variable} missing or empty. Set WEREAD_PLUGIN_DIR to the plugin directory.")
    plugin = Path(value).absolute()
    try:
        if variable == "WEREAD_KINDLE_ROOT":
            checked_stat(plugin)
            plugin = plugin / PLUGIN.relative_to("kindle_data")
            checked_stat(plugin.parent)
        check_plugin(plugin)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"invalid {variable}: {exc}") from exc
    return plugin


def build() -> None:
    cargo_build(CRATE, TARGET_DIR, "weread-worker")


def main() -> int:
    if sync(check=True):
        return 1
    plugin = find_plugin_dir()
    if "--skip-build" not in sys.argv[1:]:
        build()
    package_component(RELEASE_EXE, DIST, plugin)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
