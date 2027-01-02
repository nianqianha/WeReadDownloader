# -*- coding: utf-8 -*-
"""Validate a macOS WeReadDownloader.app bundle without installing it.

Checks the bundle layout, Info.plist against APP_VERSION, executable bits,
arm64 Mach-O headers, bundled plugin and licenses, credential/privacy scan,
and (by default on macOS) each binary's --version output.

Usage:
    python3 src/tools/verify_macos.py [WeReadDownloader.app ...]
"""
from __future__ import annotations

import argparse
import os
import plistlib
import stat
import struct
import subprocess
import sys
from pathlib import Path

if __package__:
    from .sync_version import read_app_version
    from .verify_bundle import (GUI, LICENSES, PLUGIN, WORKER, check_plugin,
                                checked_files, checked_stat)
else:
    from sync_version import read_app_version
    from verify_bundle import (GUI, LICENSES, PLUGIN, WORKER, check_plugin,
                               checked_files, checked_stat)

ROOT = Path(__file__).resolve().parents[2]
BUNDLE_ID = "com.nianqianha.weread-downloader"
MIN_SYSTEM_VERSION = "12.0"
APP_NAME = "WeReadDownloader.app"
DEFAULT_APP = ROOT / "release-macos" / APP_NAME

_CPU_TYPES = {
    0x0100000C: "arm64",
    0x0200000C: "arm64_32",
    0x01000007: "x86_64",
    0x00000007: "i386",
    0x0000000C: "arm",
}


def _fat_architectures(data: bytes, width: int, endian: str = ">") -> list[str]:
    if len(data) < 8:
        raise ValueError("truncated Mach-O fat header")
    count = struct.unpack_from(endian + "I", data, 4)[0]
    if not 1 <= count <= 64:
        raise ValueError(f"invalid Mach-O fat architecture count: {count}")
    entry_size = 32 if width == 64 else 20
    archs = []
    offset = 8
    for _ in range(count):
        if offset + entry_size > len(data):
            raise ValueError("truncated Mach-O fat header")
        if width == 64:
            cputype, _sub, slice_offset, slice_size, _align, _reserved = (
                struct.unpack_from(endian + "iiQQII", data, offset))
        else:
            cputype, _sub, slice_offset, slice_size, _align = (
                struct.unpack_from(endian + "iiIII", data, offset))
        offset += entry_size
        if slice_offset + slice_size > len(data):
            raise ValueError("truncated Mach-O slice")
        value = cputype & 0xFFFFFFFF
        archs.append(_CPU_TYPES.get(value, f"cputype:{value:#x}"))
    return archs


def macho_architectures(data: bytes) -> list[str]:
    """Return architecture names from a thin or universal Mach-O header."""
    if len(data) < 8:
        raise ValueError("truncated Mach-O header")
    magic = data[:4]
    if magic in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe"):
        endian, header_size = "<", 32 if magic == b"\xcf\xfa\xed\xfe" else 28
    elif magic in (b"\xfe\xed\xfa\xcf", b"\xfe\xed\xfa\xce"):
        endian, header_size = ">", 32 if magic == b"\xfe\xed\xfa\xcf" else 28
    elif magic == b"\xca\xfe\xba\xbe":
        return _fat_architectures(data, 32)
    elif magic == b"\xca\xfe\xba\xbf":
        return _fat_architectures(data, 64)
    elif magic == b"\xbe\xba\xfe\xca":
        return _fat_architectures(data, 32, "<")
    elif magic == b"\xbf\xba\xfe\xca":
        return _fat_architectures(data, 64, "<")
    else:
        raise ValueError("not a Mach-O binary")
    if len(data) < header_size:
        raise ValueError("truncated Mach-O header")
    cputype = struct.unpack_from(endian + "i", data, 4)[0] & 0xFFFFFFFF
    return [_CPU_TYPES.get(cputype, f"cputype:{cputype:#x}")]


def validate_info_plist(path: Path, expected_version: str | None = None) -> dict:
    checked_stat(path)
    try:
        info = plistlib.loads(path.read_bytes())
    except Exception as exc:
        raise ValueError(f"invalid Info.plist: {exc}") from exc
    if not isinstance(info, dict):
        raise ValueError("invalid Info.plist: root is not a dictionary")
    expected = expected_version or read_app_version()
    required = {
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleExecutable": GUI,
        "CFBundleIconFile": "AppIcon",
        "CFBundleName": "WeReadDownloader",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": expected,
        "CFBundleVersion": expected,
        "LSMinimumSystemVersion": MIN_SYSTEM_VERSION,
        "NSPrincipalClass": "NSApplication",
    }
    errors = [f"{key}={info.get(key)!r} (expected {want!r})"
              for key, want in required.items() if info.get(key) != want]
    if info.get("NSHighResolutionCapable") is not True:
        errors.append("NSHighResolutionCapable is not true")
    category = info.get("LSApplicationCategoryType")
    if not isinstance(category, str) or not category.strip():
        errors.append("LSApplicationCategoryType is missing or empty")
    if errors:
        raise ValueError("invalid Info.plist: " + "; ".join(errors))
    return info


def verify_binary(path: Path, name: str, version: str, *, run: bool = False) -> list[str]:
    info = checked_stat(path)
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"not a regular file: {path}")
    if info.st_size == 0:
        raise ValueError(f"empty binary: {path}")
    # Windows checkouts have no POSIX execute bits; tests there only verify layout.
    if os.name != "nt" and not info.st_mode & 0o111:
        raise ValueError(f"binary is not executable: {path}")
    data = path.read_bytes()
    archs = macho_architectures(data)
    if "arm64" not in archs:
        raise ValueError(f"{name} is not an arm64 Mach-O binary: {', '.join(archs)}")
    if run:
        result = subprocess.run(
            [str(path), "--version"], capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=30)
        expected = f"{name}@{version};"
        stdout = getattr(result, "stdout", "")
        stderr = getattr(result, "stderr", "")
        returncode = getattr(result, "returncode", 1)
        if returncode != 0 or stdout.strip() != expected:
            raise ValueError(
                f"{name} --version failed: exit={returncode} "
                f"stdout={stdout!r} stderr={stderr!r} expected={expected!r}")
    return archs


def verify_resources(resources: Path) -> int:
    plugin = resources / PLUGIN
    checked_stat(plugin)
    plugin_files = check_plugin(plugin)
    if plugin_files <= 0:
        raise ValueError(f"empty plugin directory: {plugin}")
    for filename in LICENSES:
        path = resources / filename
        info = checked_stat(path)
        if not stat.S_ISREG(info.st_mode) or not path.read_bytes().strip():
            raise ValueError(f"missing or empty license: {path}")
    for icon in ("AppIcon.icns", "AppIcon-Dark.icns", "icon.png", "icon-dark.png"):
        path = resources / icon
        info = checked_stat(path)
        if not stat.S_ISREG(info.st_mode) or info.st_size == 0:
            raise ValueError(f"missing or empty icon: {path}")
    return plugin_files


def verify_signature(app: Path) -> None:
    """Confirm the ad-hoc signature and sealed bundle contents (macOS only)."""
    try:
        subprocess.run(
            ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)],
            check=True, capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=120)
    except subprocess.CalledProcessError as exc:
        detail = (exc.stdout or "") + (exc.stderr or "")
        raise ValueError(f"codesign verification failed for {app}: {detail.strip()}") from exc


def verify_credentials(app: Path) -> str:
    tool = Path(__file__).with_name("verify_no_credentials.py")
    if not tool.is_file():
        raise ValueError(f"credential scanner not found: {tool}")
    env = dict(os.environ)
    env["PYTHONUTF8"] = "1"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    result = subprocess.run(
        [sys.executable, "-B", str(tool), str(app)],
        capture_output=True, text=True, encoding="utf-8", errors="replace", env=env)
    output = (getattr(result, "stdout", "") or "") + (getattr(result, "stderr", "") or "")
    if getattr(result, "returncode", 1) != 0:
        raise ValueError(
            f"credential/privacy scan failed for {app}:\n{output.strip()}")
    return output


def verify_app(app: Path, *, run_binaries: bool | None = None,
               expected_version: str | None = None,
               scan_credentials: bool = True) -> dict:
    app = Path(app)
    info = checked_stat(app)
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError(f"app bundle is not a directory: {app}")
    # Reject links and reparse points before reading any bundled file.
    list(checked_files(app))
    version = expected_version or read_app_version()
    info_plist = validate_info_plist(app / "Contents" / "Info.plist", version)
    run = sys.platform == "darwin" if run_binaries is None else run_binaries
    architectures = {}
    for name in (GUI, WORKER):
        path = app / "Contents" / "MacOS" / name
        architectures[name] = verify_binary(path, name, version, run=run)
    plugin_files = verify_resources(app / "Contents" / "Resources")
    if scan_credentials:
        verify_credentials(app)
    return {
        "version": version,
        "bundle_id": info_plist.get("CFBundleIdentifier"),
        "architectures": architectures,
        "plugin_files": plugin_files,
        "ran_binaries": run,
    }


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("targets", nargs="*", type=Path,
                        help=f"app bundle directory (default: {DEFAULT_APP})")
    parser.add_argument("--skip-run", "--no-run", dest="skip_run", action="store_true",
                        help="do not execute the bundled binaries --version check")
    parser.add_argument("--skip-signature", action="store_true",
                        help="do not run codesign verification on macOS")
    args = parser.parse_args(argv)
    targets = args.targets or [DEFAULT_APP]
    failed = False
    for target in targets:
        try:
            if sys.platform == "darwin" and not args.skip_signature:
                verify_signature(target)
            result = verify_app(
                target, run_binaries=False if args.skip_run else None)
        except Exception as exc:
            print("FAIL", target, type(exc).__name__, exc)
            failed = True
        else:
            print("PASS", target, result)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
