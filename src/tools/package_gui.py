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

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from sync_version import sync
from verify_bundle import (GUI, LICENSES, MANIFESTS, PLUGIN, check_version,
                           checked_stat, manifest_for, native_component, verify)

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "src" / "rust-gui"


def cargo_target_dir(variable: str, name: str, crate: Path) -> Path:
    override = os.environ.get(variable, "").strip() or os.environ.get("CARGO_TARGET_DIR", "").strip()
    if override:
        return Path(override).absolute()
    if os.name == "nt":
        base = os.environ.get("LOCALAPPDATA") or os.environ.get("TEMP") or str(Path.home())
        return Path(base) / (name + "-build") / "target"
    return crate / "target"


TARGET_DIR = cargo_target_dir("WEREAD_GUI_TARGET_DIR", GUI, CRATE)
RELEASE_EXE = TARGET_DIR / "release" / "WeReadDesktop.exe"
DIST = ROOT / "release-fresh" / GUI


def cargo_build(crate: Path, target: Path, binary: str) -> None:
    env = dict(os.environ)
    cargo = shutil.which("cargo")
    if not cargo:
        raise SystemExit("cargo not found on PATH")
    # LuaJIT and the other native dependencies must agree on their CRT.
    flags = env.get("CL", "")
    if os.name == "nt" and not re.search(r"(?i)(?:^|\s)[/-]M[DT]d?(?:\s|$)", flags):
        env["CL"] = (flags + " /MD").strip()
    env["CARGO_TARGET_DIR"] = str(target)
    cmd = [cargo, "build", "--release", "--locked",
           "--manifest-path", str(crate / "Cargo.toml"), "--bin", binary]
    if env.get("WEREAD_CARGO_OFFLINE", "").strip().lower() in ("1", "true", "yes"):
        cmd.append("--offline")
    subprocess.run(cmd, cwd=str(crate), env=env, check=True)


def build() -> None:
    cargo_build(CRATE, TARGET_DIR, GUI)


def check_destination(dist: Path) -> None:
    if not os.path.lexists(dist):
        return
    checked_stat(dist)
    if not any(dist.iterdir()):
        return
    try:
        missing, _ = verify(dist, previous=True)
        if missing:
            raise ValueError(", ".join(missing))
    except (OSError, ValueError) as exc:
        raise ValueError(f"refusing to replace unrecognized directory {dist}: {exc}") from exc


def replace_component(staged: Path, dist: Path) -> None:
    check_destination(dist)
    if not dist.exists():
        staged.rename(dist)
        return
    # Keep the old tree outside the staging context so a failed rollback
    # cannot delete the only remaining copy.
    backup = Path(tempfile.mkdtemp(prefix=".previous-", dir=dist.parent))
    previous = backup / dist.name
    try:
        dist.rename(previous)
        try:
            check_destination(previous)
            staged.rename(dist)
        except BaseException:
            if os.path.lexists(dist):
                raise RuntimeError(f"destination occupied, previous build retained at {previous}")
            previous.rename(dist)
            raise
        shutil.rmtree(previous)
    finally:
        if not previous.exists():
            backup.rmdir()


def package_component(exe: Path, dist: Path, plugin: Path | None = None) -> None:
    name = dist.name
    checked_stat(exe.parent)
    checked_stat(exe)
    data = exe.read_bytes()
    if native_component(data) != name:
        raise ValueError(f"invalid native binary: {exe}")
    check_version(name, data)
    dist.parent.mkdir(exist_ok=True)
    checked_stat(dist.parent)
    check_destination(dist)
    for source in (exe, plugin):
        if source is None:
            continue
        resolved = source.resolve(strict=True)
        if resolved.is_relative_to(dist.resolve()) or dist.parent.resolve().is_relative_to(resolved):
            raise ValueError(f"source overlaps output: {source}")

    with tempfile.TemporaryDirectory(prefix=".package-", dir=dist.parent) as scratch:
        staged = Path(scratch) / name
        staged.mkdir()
        target = staged / (name + ".exe")
        target.write_bytes(data)
        if plugin is not None:
            shutil.copytree(plugin, staged / PLUGIN)
            for filename in LICENSES:
                checked_stat(ROOT / filename)
                shutil.copy2(ROOT / filename, staged / filename)
        manifest = manifest_for(staged, name, data, packaging=True)
        (staged / MANIFESTS[name][0]).write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
        missing, _ = verify(staged)
        if missing:
            raise ValueError("inconsistent staged files: " + ", ".join(missing))
        subprocess.run([sys.executable, "-B", str(Path(__file__).with_name("verify_no_credentials.py")),
                        str(staged)], check=True)
        replace_component(staged, dist)
    print(f"Packaged {name} {manifest['version']} ({len(manifest['files'])} files)")


def main() -> int:
    if sync(check=True):
        return 1
    if "--skip-build" not in sys.argv[1:]:
        build()
    package_component(RELEASE_EXE, DIST)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
