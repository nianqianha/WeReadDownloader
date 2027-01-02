"""Sync APP_VERSION to Inno Setup, macOS Info.plist and both Cargo manifests and lockfiles.

Run with --check to report drift without modifying any files.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSION_FILE = ROOT / "src" / "weread" / "version.py"
ISS_FILE = ROOT / "packaging" / "installer" / "WeReadDesktop.iss"
PLIST_FILE = ROOT / "packaging" / "macos" / "Info.plist"
CARGO_FILE = ROOT / "src" / "rust-worker" / "Cargo.toml"
GUI_CARGO_FILE = ROOT / "src" / "rust-gui" / "Cargo.toml"

_VERSION_RE = re.compile(r'''(?m)^APP_VERSION[ \t]*=[ \t]*(["'])(\d+\.\d+\.\d+)\1[ \t]*(?:#.*)?\r?$''')
_ISS_DEFINE_RE = re.compile(r'(?m)^([ \t]*#define[ \t]+MyAppVersion[ \t]+)"[^"\r\n]*"')
_CARGO_VERSION_RE = re.compile(r'(?m)^([ \t]*version[ \t]*=[ \t]*)"[^"\r\n]*"')
_PLIST_VERSION_RE = re.compile(
    r'(<key>[ \t]*(CFBundleShortVersionString|CFBundleVersion)[ \t]*</key>\s*<string>)([^<\r\n]*)(</string>)'
)
_PLIST_VERSION_KEYS = ("CFBundleShortVersionString", "CFBundleVersion")
_SECTION = re.compile(r'(?m)^[ \t]*(\[[^\r\n#]*?\])[ \t]*(?:#.*)?\r?$')


def read_app_version() -> str:
    matches = _VERSION_RE.findall(VERSION_FILE.read_text(encoding="utf-8-sig"))
    if len(matches) != 1:
        raise ValueError(f"expected one APP_VERSION (x.y.z) in {VERSION_FILE}")
    return matches[0][1]


def _root_package(text: str, package: str, locked: bool) -> tuple[int, int]:
    headers = list(_SECTION.finditer(text))
    matches = []
    for i, header in enumerate(headers):
        if header[1] != ("[[package]]" if locked else "[package]"):
            continue
        start = header.end()
        end = headers[i + 1].start() if i + 1 < len(headers) else len(text)
        block = text[start:end]
        if re.search(r'(?m)^[ \t]*name[ \t]*=[ \t]*"' + re.escape(package) + '"', block):
            if not locked or not re.search(r'(?m)^source\s*=', block):
                matches.append((start, end))
    if len(matches) != 1:
        raise ValueError(f"expected one local package {package}")
    return matches[0]


def _update_plist_versions(text: str, version: str) -> str:
    matches = list(_PLIST_VERSION_RE.finditer(text))
    if sorted(m.group(2) for m in matches) != sorted(_PLIST_VERSION_KEYS):
        raise ValueError(
            f"expected one {' and one '.join(_PLIST_VERSION_KEYS)} field"
        )
    return _PLIST_VERSION_RE.sub(lambda m: m.group(1) + version + m.group(4), text)


def sync(check: bool = False) -> int:
    changes = {}
    path = VERSION_FILE
    try:
        version = read_app_version()
        targets = [(ISS_FILE, None)]
        for manifest, package in ((CARGO_FILE, "weread-worker"), (GUI_CARGO_FILE, "weread-desktop")):
            targets.extend([(manifest, package), (manifest.with_suffix(".lock"), package)])
        # Kept optional for legacy fixtures that only contain Windows packaging inputs.
        if PLIST_FILE.parent.exists():
            targets.append((PLIST_FILE, None))
        for path, package in targets:
            text = path.read_bytes().decode("utf-8")
            if path == PLIST_FILE:
                updated = _update_plist_versions(text, version)
            else:
                start, end = 0, len(text)
                pattern = _ISS_DEFINE_RE
                if package:
                    start, end = _root_package(text, package, path.suffix == ".lock")
                    pattern = _CARGO_VERSION_RE
                matches = list(pattern.finditer(text, start, end))
                if len(matches) != 1:
                    raise ValueError("expected one version field")
                m = matches[0]
                updated = text[:m.end(1)] + f'"{version}"' + text[m.end():]
            if updated != text:
                changes[path] = updated
        for path, updated in changes.items():
            print(f"[sync_version] {'drift' if check else 'updating'}: {path} -> {version}")
            if not check:
                path.write_bytes(updated.encode("utf-8"))
    except (OSError, ValueError) as exc:
        print(f"[sync_version] {path}: {exc}", file=sys.stderr)
        return 1
    if not changes:
        print(f"[sync_version] OK {version}")
    return int(check and bool(changes))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    raise SystemExit(sync(parser.parse_args().check))
