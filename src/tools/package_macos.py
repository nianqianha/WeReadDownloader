# -*- coding: utf-8 -*-
"""Build and package WeReadDownloader.app for macOS (arm64 first).

Builds or reuses locked release binaries, validates the external Lua plugin,
creates .icns icons with sips/iconutil, assembles the app bundle, signs it
ad-hoc, and writes DMG and ZIP artifacts with SHA-256 output.

Usage:
    WEREAD_PLUGIN_DIR=/path/to/weread.koplugin python3 src/tools/package_macos.py
    python3 src/tools/package_macos.py --skip-build --output-dir ... --app-dir ...

Set WEREAD_GUI_TARGET_DIR / WEREAD_CARGO_TARGET_DIR (or CARGO_TARGET_DIR) to
reuse release binaries from custom target directories.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import plistlib
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path
from typing import Sequence

from sync_version import read_app_version, sync
from verify_bundle import (GUI, LICENSES, PLUGIN, WORKER, check_plugin,
                           checked_stat)
from verify_macos import macho_architectures

ROOT = Path(__file__).resolve().parents[2]
GUI_CRATE = ROOT / "src" / "rust-gui"
WORKER_CRATE = ROOT / "src" / "rust-worker"
INFO_PLIST = ROOT / "packaging" / "macos" / "Info.plist"
DEFAULT_OUTPUT_DIR = ROOT / "release-macos"
DEFAULT_ICONS_DIR = ROOT / "src" / "rust-gui" / "assets"
APP_NAME = "WeReadDownloader.app"
BUNDLE_ID = "com.nianqianha.weread-downloader"
DMG_NAME = "WeReadDownloader-macOS-arm64.dmg"
ZIP_NAME = "WeReadDownloader-macOS-arm64.zip"
GUI_BINARY_NAME = GUI
WORKER_BINARY_NAME = WORKER
WORKER_CARGO_BIN = "weread-worker"

ICON_SPECS = (
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
)


def cargo_target_dir(variable: str, name: str, crate: Path) -> Path:
    override = os.environ.get(variable, "").strip() or os.environ.get("CARGO_TARGET_DIR", "").strip()
    if override:
        return Path(override).absolute()
    return crate / "target"


def gui_binary_path() -> Path:
    return cargo_target_dir("WEREAD_GUI_TARGET_DIR", GUI, GUI_CRATE) / "release" / GUI_BINARY_NAME


def worker_binary_path() -> Path:
    return cargo_target_dir("WEREAD_CARGO_TARGET_DIR", WORKER, WORKER_CRATE) / "release" / WORKER_CARGO_BIN


def cargo_build(crate: Path, target_dir: Path, binary: str) -> None:
    crate = Path(crate).absolute()
    cargo = shutil.which("cargo")
    if not cargo:
        raise SystemExit("cargo not found on PATH")
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir)
    cmd = [cargo, "+stable", "build", "--release", "--locked",
           "--manifest-path", str(crate / "Cargo.toml"), "--bin", binary]
    if env.get("WEREAD_CARGO_OFFLINE", "").strip().lower() in ("1", "true", "yes"):
        cmd.append("--offline")
    subprocess.run(cmd, cwd=str(crate), env=env, check=True)


def build_binaries() -> None:
    cargo_build(GUI_CRATE, cargo_target_dir("WEREAD_GUI_TARGET_DIR", GUI, GUI_CRATE),
                GUI_BINARY_NAME)
    cargo_build(WORKER_CRATE, cargo_target_dir("WEREAD_CARGO_TARGET_DIR", WORKER, WORKER_CRATE),
                WORKER_CARGO_BIN)


def validate_plugin(plugin: Path) -> int:
    info = checked_stat(plugin)
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError(f"plugin is not a directory: {plugin}")
    return check_plugin(plugin)


def find_plugin_dir() -> Path:
    value = os.environ.get("WEREAD_PLUGIN_DIR", "").strip()
    if not value:
        raise SystemExit(
            "WEREAD_PLUGIN_DIR missing or empty. Set WEREAD_PLUGIN_DIR to the plugin directory.")
    plugin = Path(value).absolute()
    try:
        validate_plugin(plugin)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"invalid WEREAD_PLUGIN_DIR: {exc}") from exc
    return plugin


def resolve_icon_sources(icons: Path | None = None) -> tuple[Path, Path | None]:
    root = DEFAULT_ICONS_DIR if icons is None else Path(icons).expanduser().absolute()
    if root.is_dir():
        checked_stat(root)
        light = root / "icon.png"
        dark = root / "icon-dark.png"
    elif root.is_file():
        checked_stat(root)
        light = root
        dark = root.with_name("icon-dark.png")
    else:
        raise ValueError(f"icon source not found: {root}")
    if not light.is_file():
        raise ValueError(f"light icon source not found: {light}")
    checked_stat(light)
    if dark.exists():
        checked_stat(dark)
        if not dark.is_file():
            raise ValueError(f"dark icon source is not a file: {dark}")
    else:
        dark = None
    return light, dark


def build_icns(source_png: Path, output_icns: Path) -> None:
    if not source_png.is_file():
        raise ValueError(f"icon source not found: {source_png}")
    output_icns.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="weread-iconset-") as tmp:
        iconset = Path(tmp) / "AppIcon.iconset"
        iconset.mkdir()
        for filename, size in ICON_SPECS:
            subprocess.run(
                ["sips", "-z", str(size), str(size), str(source_png),
                 "--out", str(iconset / filename)],
                check=True)
        subprocess.run(
            ["iconutil", "-c", "icns", str(iconset), "-o", str(output_icns)],
            check=True)


def build_icons(light_png: Path, dark_png: Path | None, resources: Path) -> tuple[Path, Path]:
    resources.mkdir(parents=True, exist_ok=True)
    light_icns = resources / "AppIcon.icns"
    dark_icns = resources / "AppIcon-Dark.icns"
    build_icns(light_png, light_icns)
    # Fall back to the light source so both icons always come from the same pipeline.
    build_icns(dark_png or light_png, dark_icns)
    return light_icns, dark_icns


def _validate_file(path: Path, label: str) -> None:
    info = checked_stat(path)
    if not stat.S_ISREG(info.st_mode) or info.st_size == 0:
        raise ValueError(f"missing or empty {label}: {path}")


def _validate_sources(sources: Sequence[Path], app: Path) -> None:
    app_resolved = app.resolve()
    for source in sources:
        resolved = source.resolve(strict=True)
        if resolved.is_relative_to(app_resolved) or app_resolved.is_relative_to(resolved):
            raise ValueError(f"source overlaps output: {source}")


def validate_binary_arch(path: Path, label: str) -> None:
    _validate_file(path, label)
    archs = macho_architectures(path.read_bytes())
    if "arm64" not in archs:
        raise ValueError(f"{label} is not an arm64 Mach-O binary: {', '.join(archs)}")


def create_bundle(app: Path, *, gui_binary: Path, worker_binary: Path,
                  plugin: Path, info_plist: Path,
                  light_icon: Path, dark_icon: Path | None = None,
                  license_paths: Sequence[Path] | None = None) -> None:
    gui_binary = Path(gui_binary)
    worker_binary = Path(worker_binary)
    plugin = Path(plugin)
    info_plist = Path(info_plist)
    light_icon = Path(light_icon)
    dark_icon = None if dark_icon is None else Path(dark_icon)
    licenses = tuple(Path(p) for p in (license_paths if license_paths is not None
                                       else (ROOT / name for name in LICENSES)))
    if len(licenses) != len(LICENSES):
        raise ValueError(f"expected {len(LICENSES)} license files, got {len(licenses)}")
    validate_binary_arch(gui_binary, "GUI binary")
    validate_binary_arch(worker_binary, "Worker binary")
    _validate_file(info_plist, "Info.plist")
    _validate_file(light_icon, "light icon")
    if dark_icon is not None:
        _validate_file(dark_icon, "dark icon")
    for path in licenses:
        _validate_file(path, "license")
    validate_plugin(plugin)
    _validate_sources((gui_binary, worker_binary, plugin, info_plist, light_icon,
                       *([] if dark_icon is None else [dark_icon]), *licenses), app)

    app = Path(app)
    if os.path.lexists(app):
        info = checked_stat(app)
        if not stat.S_ISDIR(info.st_mode) or any(app.iterdir()):
            raise ValueError(f"refusing to reuse non-empty app directory: {app}")
    else:
        app.mkdir(parents=True)
    contents = app / "Contents"
    macos_dir = contents / "MacOS"
    resources = contents / "Resources"
    macos_dir.mkdir(parents=True)
    resources.mkdir(parents=True)

    for source, name in ((gui_binary, GUI_BINARY_NAME), (worker_binary, WORKER_BINARY_NAME)):
        target = macos_dir / name
        shutil.copyfile(source, target)
        os.chmod(target, 0o755)
    shutil.copyfile(info_plist, contents / "Info.plist")
    (resources / PLUGIN).parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(plugin, resources / PLUGIN)
    for source, name in zip(licenses, LICENSES):
        shutil.copyfile(source, resources / name)
    build_icons(light_icon, dark_icon, resources)
    # 运行中的 Dock 图标从这里读取；--icons 对深/浅图标同样生效。
    shutil.copyfile(light_icon, resources / "icon.png")
    shutil.copyfile(dark_icon or light_icon, resources / "icon-dark.png")


def check_replaceable(app: Path) -> None:
    app = Path(app)
    if not os.path.lexists(app):
        return
    info = checked_stat(app)
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError(f"refusing to replace non-directory app bundle: {app}")
    if not any(app.iterdir()):
        return
    info_plist = app / "Contents" / "Info.plist"
    try:
        data = plistlib.loads(info_plist.read_bytes())
    except Exception as exc:
        raise ValueError(f"refusing to replace unrecognized directory {app}: {exc}") from exc
    if (not isinstance(data, dict)
            or data.get("CFBundleIdentifier") != BUNDLE_ID
            or data.get("CFBundleExecutable") != GUI_BINARY_NAME):
        raise ValueError(f"refusing to replace unrecognized app bundle: {app}")


def install_app(staged: Path, app: Path) -> None:
    Path(app).parent.mkdir(parents=True, exist_ok=True)
    check_replaceable(app)
    if not os.path.lexists(app):
        Path(staged).rename(app)
        return
    backup_root = Path(tempfile.mkdtemp(prefix=".previous-", dir=str(Path(app).parent)))
    previous = backup_root / Path(app).name
    try:
        Path(app).rename(previous)
        try:
            Path(staged).rename(app)
        except BaseException:
            if not os.path.lexists(app):
                previous.rename(app)
            raise
        shutil.rmtree(previous)
    finally:
        # Keep the old tree in place if restoring it failed.
        if not previous.exists() and backup_root.exists():
            backup_root.rmdir()


def sign_app(app: Path) -> None:
    app = Path(app)
    worker = app / "Contents" / "MacOS" / WORKER
    # 先签嵌套的 Worker 可执行文件，再签整个 bundle；Apple 不建议用 --deep 签名。
    subprocess.run(["codesign", "--force", "--sign", "-", str(worker)], check=True)
    subprocess.run(["codesign", "--force", "--sign", "-", str(app)], check=True)
    subprocess.run(
        ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)],
        check=True)


def create_dmg(app: Path, output: Path) -> None:
    app = Path(app)
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    if os.path.lexists(output):
        output.unlink()
    with tempfile.TemporaryDirectory(prefix=".dmg-", dir=str(output.parent)) as staging:
        staged = Path(staging)
        shutil.copytree(app, staged / app.name, symlinks=True)
        try:
            os.symlink("/Applications", staged / "Applications")
        except (OSError, NotImplementedError):
            # Windows 等无法创建符号链接的测试环境仍验证源目录。
            pass
        subprocess.run(
            ["hdiutil", "create", "-volname", "WeReadDownloader",
             "-srcfolder", str(staged), "-ov", "-format", "UDZO", str(output)],
            check=True)


def create_zip(app: Path, output: Path) -> None:
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    if os.path.lexists(output):
        output.unlink()
    subprocess.run(
        ["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", str(app), str(output)],
        check=True)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def package(plugin: Path, gui_binary: Path, worker_binary: Path,
            light_icon: Path, dark_icon: Path | None,
            output_dir: Path, app_dir: Path,
            info_plist: Path | None = None) -> tuple[Path, Path, Path]:
    output_dir = Path(output_dir)
    app_dir = Path(app_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    app_dir.parent.mkdir(parents=True, exist_ok=True)
    check_replaceable(app_dir)
    with tempfile.TemporaryDirectory(prefix=".package-", dir=str(app_dir.parent)) as scratch:
        staged = Path(scratch) / app_dir.name
        create_bundle(staged, gui_binary=gui_binary, worker_binary=worker_binary,
                      plugin=plugin, info_plist=INFO_PLIST if info_plist is None else info_plist,
                      light_icon=light_icon, dark_icon=dark_icon)
        sign_app(staged)
        install_app(staged, app_dir)
    dmg = output_dir / DMG_NAME
    zip_path = output_dir / ZIP_NAME
    create_dmg(app_dir, dmg)
    create_zip(app_dir, zip_path)
    return app_dir, dmg, zip_path


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-build", action="store_true",
                        help="reuse existing release binaries from the target directories")
    parser.add_argument("--output-dir", type=Path, default=DEFAULT_OUTPUT_DIR,
                        help=f"artifact directory (default: {DEFAULT_OUTPUT_DIR})")
    parser.add_argument("--app-dir", type=Path, default=None,
                        help="output .app bundle path (default: <output-dir>/WeReadDownloader.app)")
    parser.add_argument("--icons", type=Path, default=None,
                        help="icon.png directory or file (default: src/rust-gui/assets)")
    parser.add_argument("--gui-binary", type=Path, default=None,
                        help="release WeReadDesktop path with --skip-build")
    parser.add_argument("--worker-binary", type=Path, default=None,
                        help="release weread-worker path with --skip-build")
    args = parser.parse_args(argv)

    if sync(check=True):
        return 1
    version = read_app_version()
    plugin = find_plugin_dir()
    if not args.skip_build:
        build_binaries()
    gui_binary = (args.gui_binary.absolute() if args.gui_binary
                  else gui_binary_path())
    worker_binary = (args.worker_binary.absolute() if args.worker_binary
                     else worker_binary_path())
    light_icon, dark_icon = resolve_icon_sources(args.icons)
    output_dir = args.output_dir.absolute()
    app_dir = args.app_dir.absolute() if args.app_dir else output_dir / APP_NAME
    app, dmg, zip_path = package(
        plugin, gui_binary, worker_binary, light_icon, dark_icon, output_dir, app_dir)
    print(f"[package_macos] built {APP_NAME} {version}")
    print(f"[package_macos] app: {app}")
    for artifact in (dmg, zip_path):
        print(f"[package_macos] artifact: {artifact} SHA-256: {sha256_file(artifact)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
