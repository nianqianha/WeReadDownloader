# -*- coding: utf-8 -*-
"""Cross-platform tests for macOS packaging, version sync and bundle checks."""
from __future__ import annotations

import hashlib
import os
import shutil
import struct
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ROOT / "src" / "tools"
sys.path.insert(0, str(TOOLS))

import package_macos  # noqa: E402
import sync_version  # noqa: E402
import verify_bundle  # noqa: E402
import verify_macos  # noqa: E402

PLUGIN_MODULES = ("crypto", "reader_state", "protocol", "annotation_source",
                  "content", "annotations")
CPU_TYPES = {"arm64": 0x0100000C, "x86_64": 0x01000007}


def _thin_macho(arch: str = "arm64", extra: bytes = b"") -> bytes:
    header = struct.pack("<IiiIIIII", 0xFEEDFACF, CPU_TYPES[arch], 0, 2, 0, 0, 0, 0)
    return header + extra


def _fat_macho(*archs: str) -> bytes:
    slices = [_thin_macho(arch) for arch in archs]
    offset = 8 + 20 * len(slices)
    entries = []
    for arch, data in zip(archs, slices):
        entries.append(struct.pack(">iiIII", CPU_TYPES[arch], 0, offset, len(data), 0))
        offset += len(data)
    return struct.pack(">II", 0xCAFEBABE, len(slices)) + b"".join(entries) + b"".join(slices)


def _write_plugin(root: Path, *, empty_module: str | None = None) -> Path:
    plugin = root / "weread.koplugin"
    for module in PLUGIN_MODULES:
        path = plugin / "weread" / "lib" / f"{module}.lua"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("" if module == empty_module else "return {}\n", encoding="utf-8")
    return plugin


def _info_plist_text(version: str, *,
                     bundle_id: str = "com.nianqianha.weread-downloader") -> str:
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
\t<key>CFBundleExecutable</key>
\t<string>WeReadDesktop</string>
\t<key>CFBundleIconFile</key>
\t<string>AppIcon</string>
\t<key>CFBundleIdentifier</key>
\t<string>{bundle_id}</string>
\t<key>CFBundleName</key>
\t<string>WeReadDownloader</string>
\t<key>CFBundlePackageType</key>
\t<string>APPL</string>
\t<key>CFBundleShortVersionString</key>
\t<string>{version}</string>
\t<key>CFBundleVersion</key>
\t<string>{version}</string>
\t<key>LSApplicationCategoryType</key>
\t<string>public.app-category.utilities</string>
\t<key>LSMinimumSystemVersion</key>
\t<string>12.0</string>
\t<key>NSHighResolutionCapable</key>
\t<true/>
\t<key>NSPrincipalClass</key>
\t<string>NSApplication</string>
</dict>
</plist>
"""


def _make_app(app: Path, version: str, *, plugin: Path | None = None) -> Path:
    contents = app / "Contents"
    macos = contents / "MacOS"
    resources = contents / "Resources"
    macos.mkdir(parents=True)
    resources.mkdir(parents=True)
    (contents / "Info.plist").write_text(_info_plist_text(version), encoding="utf-8")
    for name in ("WeReadDesktop", "WeReadWorker"):
        binary = macos / name
        binary.write_bytes(_thin_macho("arm64"))
        os.chmod(binary, 0o755)
    shutil.copytree(plugin, resources / verify_bundle.PLUGIN)
    (resources / "LICENSE").write_text("license\n", encoding="utf-8")
    (resources / "THIRD_PARTY_LICENSES.txt").write_text("third party\n", encoding="utf-8")
    for icon in ("AppIcon.icns", "AppIcon-Dark.icns"):
        (resources / icon).write_bytes(b"icns" + b"\0" * 12)
    for icon in ("icon.png", "icon-dark.png"):
        (resources / icon).write_bytes(b"png")
    return app


def _sync_project(tmp_path: Path, version: str = "1.2.3") -> Path:
    tools = tmp_path / "src" / "tools"
    tools.mkdir(parents=True)
    shutil.copyfile(TOOLS / "sync_version.py", tools / "sync_version.py")

    def put(relative: str, text: str) -> None:
        path = tmp_path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    put("src/weread/version.py", f'APP_VERSION = "{version}"\n')
    put("packaging/installer/WeReadDesktop.iss", f'#define MyAppVersion "{version}"\n')
    for crate, package in (("gui", "weread-desktop"), ("worker", "weread-worker")):
        put(f"src/rust-{crate}/Cargo.toml",
            f'[package]\nname = "{package}"\nversion = "{version}"\n')
        put(f"src/rust-{crate}/Cargo.lock",
            f'version = 4\n[[package]]\nname = "foo"\nversion = "5"\n'
            f'[[package]]\nname = "{package}"\nversion = "{version}"\n')
    put("packaging/macos/Info.plist", _info_plist_text(version))
    return tmp_path


def _run_sync(project: Path, *args: str, expected: int = 0) -> str:
    env = dict(os.environ, PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1")
    result = subprocess.run(
        [sys.executable, "-B", "src/tools/sync_version.py", *args],
        cwd=project, env=env, capture_output=True, encoding="utf-8")
    assert result.returncode == expected, result.stdout + result.stderr
    return result.stdout + result.stderr


def test_committed_info_plist_matches_version():
    info = verify_macos.validate_info_plist(ROOT / "packaging/macos/Info.plist")
    assert info["CFBundleIdentifier"] == "com.nianqianha.weread-downloader"
    assert info["CFBundleExecutable"] == "WeReadDesktop"
    assert info["CFBundleIconFile"] == "AppIcon"
    assert info["CFBundlePackageType"] == "APPL"
    assert info["CFBundleShortVersionString"] == sync_version.read_app_version()
    assert info["CFBundleVersion"] == sync_version.read_app_version()
    assert info["LSMinimumSystemVersion"] == "12.0"
    assert info["NSHighResolutionCapable"] is True
    assert info["LSApplicationCategoryType"]


def test_sync_version_updates_and_checks_info_plist(tmp_path):
    project = _sync_project(tmp_path)
    _run_sync(project, "--check")
    plist = project / "packaging/macos/Info.plist"
    version = project / "src/weread/version.py"
    version_files = [
        project / "packaging/installer/WeReadDesktop.iss",
        project / "src/rust-gui/Cargo.toml",
        project / "src/rust-gui/Cargo.lock",
        project / "src/rust-worker/Cargo.toml",
        project / "src/rust-worker/Cargo.lock",
        plist,
    ]
    original = {path: path.read_bytes() for path in version_files}
    times = {path: path.stat().st_mtime_ns for path in version_files}

    version.write_text('APP_VERSION = "1.2.4"\n', encoding="utf-8")
    output = _run_sync(project, "--check", expected=1)
    assert output.count("drift") == 6
    assert "Info.plist" in output
    assert all(path.read_bytes() == data for path, data in original.items())
    assert times == {path: path.stat().st_mtime_ns for path in version_files}

    _run_sync(project)
    text = plist.read_text(encoding="utf-8")
    assert text.count("<string>1.2.4</string>") == 2
    assert "1.2.3" not in text
    assert "com.nianqianha.weread-downloader" in text
    _run_sync(project, "--check")

    # A malformed plist aborts before any target is rewritten.
    version.write_text('APP_VERSION = "1.2.5"\n', encoding="utf-8")
    corrupt = text.replace(
        "<key>CFBundleVersion</key>\n\t<string>1.2.4</string>", "").encode("utf-8")
    plist.write_bytes(corrupt)
    iss_before = (project / "packaging/installer/WeReadDesktop.iss").read_bytes()
    output = _run_sync(project, expected=1)
    assert "Info.plist" in output and "CFBundle" in output
    assert (project / "packaging/installer/WeReadDesktop.iss").read_bytes() == iss_before
    assert plist.read_bytes() == corrupt


def test_sync_version_requires_info_plist(tmp_path):
    project = _sync_project(tmp_path)
    (project / "packaging/macos/Info.plist").unlink()
    output = _run_sync(project, "--check", expected=1)
    assert "Info.plist" in output


def test_plugin_validation_and_environment(tmp_path, monkeypatch):
    plugin = _write_plugin(tmp_path / "ok")
    assert package_macos.validate_plugin(plugin) == len(PLUGIN_MODULES)

    monkeypatch.setenv("WEREAD_PLUGIN_DIR", str(plugin))
    assert package_macos.find_plugin_dir() == plugin.absolute()
    monkeypatch.setenv("WEREAD_PLUGIN_DIR", str(tmp_path / "missing"))
    with pytest.raises(SystemExit, match="WEREAD_PLUGIN_DIR"):
        package_macos.find_plugin_dir()
    monkeypatch.delenv("WEREAD_PLUGIN_DIR")
    with pytest.raises(SystemExit, match="WEREAD_PLUGIN_DIR"):
        package_macos.find_plugin_dir()

    with pytest.raises(ValueError, match="empty module"):
        package_macos.validate_plugin(_write_plugin(tmp_path / "empty", empty_module="content"))
    missing = _write_plugin(tmp_path / "missing-module")
    (missing / "weread/lib/annotations.lua").unlink()
    with pytest.raises(FileNotFoundError):
        package_macos.validate_plugin(missing)
    not_dir = tmp_path / "not-dir.txt"
    not_dir.write_text("x", encoding="utf-8")
    with pytest.raises(ValueError, match="not a directory"):
        package_macos.validate_plugin(not_dir)


def test_resolve_icon_sources(tmp_path):
    assets = tmp_path / "assets"
    assets.mkdir()
    light = assets / "icon.png"
    light.write_bytes(b"png")
    assert package_macos.resolve_icon_sources(assets) == (light, None)
    dark = assets / "icon-dark.png"
    dark.write_bytes(b"png")
    assert package_macos.resolve_icon_sources(assets) == (light, dark)
    assert package_macos.resolve_icon_sources(light) == (light, dark)
    with pytest.raises(ValueError, match="icon source not found"):
        package_macos.resolve_icon_sources(tmp_path / "missing")


def test_build_icons_uses_sips_and_iconutil(tmp_path, monkeypatch):
    calls = []

    def fake_run(cmd, **kwargs):
        calls.append((list(cmd), kwargs))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(subprocess, "run", fake_run)
    light = tmp_path / "icon.png"
    dark = tmp_path / "icon-dark.png"
    light.write_bytes(b"png")
    dark.write_bytes(b"png")

    resources = tmp_path / "resources"
    package_macos.build_icons(light, dark, resources)
    sips = [cmd for cmd, _ in calls if cmd[0] == "sips"]
    iconutil = [cmd for cmd, _ in calls if cmd[0] == "iconutil"]
    assert len(sips) == 20
    assert len(iconutil) == 2
    assert all(kwargs.get("check") is True for _, kwargs in calls)
    assert [Path(cmd[6]).name for cmd in sips[:10]] == [
        name for name, _ in package_macos.ICON_SPECS]
    assert [(cmd[2], cmd[3]) for cmd in sips[:10]] == [
        (str(size), str(size)) for _, size in package_macos.ICON_SPECS]
    assert {cmd[4] for cmd in sips[:10]} == {str(light)}
    assert {cmd[4] for cmd in sips[10:]} == {str(dark)}
    assert iconutil[0][:3] == ["iconutil", "-c", "icns"]
    assert Path(iconutil[0][3]).name == "AppIcon.iconset"
    assert iconutil[0][4:] == ["-o", str(resources / "AppIcon.icns")]
    assert iconutil[1][:3] == ["iconutil", "-c", "icns"]
    assert Path(iconutil[1][3]).name == "AppIcon.iconset"
    assert iconutil[1][4:] == ["-o", str(resources / "AppIcon-Dark.icns")]
    # Temporary iconset paths differ between the two invocations.
    assert iconutil[0][3] != iconutil[1][3]

    calls.clear()
    fallback = tmp_path / "fallback"
    package_macos.build_icons(light, None, fallback)
    sips = [cmd for cmd, _ in calls if cmd[0] == "sips"]
    iconutil = [cmd for cmd, _ in calls if cmd[0] == "iconutil"]
    assert len(sips) == 20 and len(iconutil) == 2
    assert {cmd[4] for cmd in sips} == {str(light)}
    assert iconutil[0][-1] == str(fallback / "AppIcon.icns")
    assert iconutil[1][-1] == str(fallback / "AppIcon-Dark.icns")


def test_create_bundle_layout_licenses_and_plugin(tmp_path, monkeypatch):
    calls = []
    monkeypatch.setattr(
        subprocess, "run",
        lambda cmd, **kwargs: calls.append(list(cmd)) or subprocess.CompletedProcess(cmd, 0))
    gui = tmp_path / "release/WeReadDesktop"
    worker = tmp_path / "release/weread-worker"
    gui.parent.mkdir()
    gui.write_bytes(_thin_macho("arm64") + b"gui")
    worker.write_bytes(_thin_macho("arm64") + b"worker")
    plugin = _write_plugin(tmp_path / "plugin-src")
    info_plist = tmp_path / "Info.plist"
    info_plist.write_bytes(_info_plist_text(sync_version.read_app_version()).encode("utf-8"))
    light = tmp_path / "icon.png"
    dark = tmp_path / "icon-dark.png"
    light.write_bytes(b"png")
    dark.write_bytes(b"png")
    licenses = [tmp_path / "LICENSE", tmp_path / "THIRD_PARTY_LICENSES.txt"]
    licenses[0].write_bytes(b"license bytes")
    licenses[1].write_bytes(b"third party bytes")

    app = tmp_path / "out/WeReadDownloader.app"
    package_macos.create_bundle(
        app, gui_binary=gui, worker_binary=worker, plugin=plugin,
        info_plist=info_plist, light_icon=light, dark_icon=dark,
        license_paths=licenses)

    assert (app / "Contents/Info.plist").read_bytes() == info_plist.read_bytes()
    assert (app / "Contents/MacOS/WeReadDesktop").read_bytes() == gui.read_bytes()
    assert (app / "Contents/MacOS/WeReadWorker").read_bytes() == worker.read_bytes()
    if os.name != "nt":
        for name in ("WeReadDesktop", "WeReadWorker"):
            assert (app / "Contents/MacOS" / name).stat().st_mode & 0o111
    resources = app / "Contents/Resources"
    bundled = resources / verify_bundle.PLUGIN
    for module in PLUGIN_MODULES:
        assert (bundled / "weread/lib" / f"{module}.lua").read_text(encoding="utf-8") == "return {}\n"
    assert (resources / "LICENSE").read_bytes() == b"license bytes"
    assert (resources / "THIRD_PARTY_LICENSES.txt").read_bytes() == b"third party bytes"
    iconutil = [cmd for cmd in calls if cmd[0] == "iconutil"]
    assert [cmd[-1] for cmd in iconutil] == [
        str(resources / "AppIcon.icns"), str(resources / "AppIcon-Dark.icns")]
    assert (resources / "icon.png").read_bytes() == light.read_bytes()
    assert (resources / "icon-dark.png").read_bytes() == dark.read_bytes()


def test_validate_binary_arch_accepts_arm64_and_rejects_intel(tmp_path):
    arm = tmp_path / "arm"
    arm.write_bytes(_thin_macho("arm64"))
    package_macos.validate_binary_arch(arm, "GUI binary")
    universal = tmp_path / "universal"
    universal.write_bytes(_fat_macho("x86_64", "arm64"))
    package_macos.validate_binary_arch(universal, "GUI binary")
    intel = tmp_path / "intel"
    intel.write_bytes(_thin_macho("x86_64"))
    with pytest.raises(ValueError, match="arm64"):
        package_macos.validate_binary_arch(intel, "GUI binary")
    empty = tmp_path / "empty"
    empty.write_bytes(b"")
    with pytest.raises(ValueError, match="empty"):
        package_macos.validate_binary_arch(empty, "GUI binary")
    foreign = tmp_path / "foreign"
    foreign.write_bytes(b"MZ" + b"\0" * 64)
    with pytest.raises(ValueError, match="not a Mach-O"):
        package_macos.validate_binary_arch(foreign, "GUI binary")


def test_package_main_orchestrates_bundle_signing_and_archives(tmp_path, monkeypatch, capsys):
    version = sync_version.read_app_version()
    gui = tmp_path / "release/WeReadDesktop"
    worker = tmp_path / "release/weread-worker"
    gui.parent.mkdir()
    gui.write_bytes(_thin_macho("arm64"))
    worker.write_bytes(_thin_macho("arm64"))
    plugin = _write_plugin(tmp_path / "plugin-src")
    icons = tmp_path / "icons"
    icons.mkdir()
    (icons / "icon.png").write_bytes(b"png")
    (icons / "icon-dark.png").write_bytes(b"png")
    output = tmp_path / "release-macos"
    app = output / "WeReadDownloader.app"
    calls = []

    def fake_run(cmd, **kwargs):
        calls.append(list(cmd))
        if cmd[0] == "hdiutil":
            Path(cmd[-1]).write_bytes(b"dmg")
        elif cmd[0] == "ditto":
            Path(cmd[-1]).write_bytes(b"zip")
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setenv("WEREAD_PLUGIN_DIR", str(plugin))
    monkeypatch.setattr(subprocess, "run", fake_run)
    result = package_macos.main([
        "--skip-build", "--gui-binary", str(gui), "--worker-binary", str(worker),
        "--icons", str(icons), "--output-dir", str(output), "--app-dir", str(app)])
    assert result == 0
    captured = capsys.readouterr().out
    assert "SHA-256" in captured
    assert "WeReadDownloader-macOS-arm64.dmg" in captured
    assert "WeReadDownloader-macOS-arm64.zip" in captured
    assert (app / "Contents/Info.plist").is_file()
    assert (app / "Contents/MacOS/WeReadDesktop").read_bytes() == gui.read_bytes()
    assert (app / "Contents/MacOS/WeReadWorker").read_bytes() == worker.read_bytes()
    assert (app / "Contents/Resources" / verify_bundle.PLUGIN).is_dir()
    signing = [cmd for cmd in calls if cmd[0] == "codesign"]
    assert signing[0][:4] == ["codesign", "--force", "--sign", "-"]
    assert signing[0][-1].replace("\\", "/").endswith(
        "WeReadDownloader.app/Contents/MacOS/WeReadWorker")
    assert signing[1][:4] == ["codesign", "--force", "--sign", "-"]
    assert signing[1][-1].replace("\\", "/").endswith("WeReadDownloader.app")
    assert all("--deep" not in cmd for cmd in signing[:2])
    assert signing[2][:5] == ["codesign", "--verify", "--deep", "--strict", "--verbose=2"]
    assert any(cmd[0] == "hdiutil" for cmd in calls)
    assert any(cmd[0] == "ditto" for cmd in calls)
    assert not any(p.name.startswith((".package-", ".previous-")) for p in output.iterdir())

    # A valid existing bundle is replaced; an unrelated directory is refused.
    sentinel = app / "old-sentinel.txt"
    sentinel.write_text("old", encoding="utf-8")
    assert package_macos.main([
        "--skip-build", "--gui-binary", str(gui), "--worker-binary", str(worker),
        "--icons", str(icons), "--output-dir", str(output), "--app-dir", str(app)]) == 0
    assert not sentinel.exists()
    stranger = tmp_path / "stranger"
    stranger.mkdir()
    (stranger / "keep.txt").write_text("keep", encoding="utf-8")
    with pytest.raises(ValueError, match="refusing"):
        package_macos.check_replaceable(stranger)


def test_cargo_build_uses_stable_and_target_dir(tmp_path, monkeypatch):
    calls = []
    monkeypatch.setattr(shutil, "which", lambda name: "mock-cargo")
    monkeypatch.setattr(
        subprocess, "run",
        lambda cmd, **kwargs: calls.append((list(cmd), kwargs)) or subprocess.CompletedProcess(cmd, 0))
    monkeypatch.delenv("WEREAD_CARGO_OFFLINE", raising=False)
    crate = tmp_path / "crate"
    crate.mkdir()
    target = tmp_path / "target"
    package_macos.cargo_build(crate, target, "WeReadDesktop")
    command, kwargs = calls[-1]
    assert command == [
        "mock-cargo", "+stable", "build", "--release", "--locked",
        "--manifest-path", str(crate / "Cargo.toml"), "--bin", "WeReadDesktop"]
    assert kwargs["cwd"] == str(crate)
    assert kwargs["env"]["CARGO_TARGET_DIR"] == str(target)
    assert kwargs["check"] is True
    monkeypatch.setenv("WEREAD_CARGO_OFFLINE", "true")
    package_macos.cargo_build(crate, target, "weread-worker")
    assert calls[-1][0][-3:] == ["--bin", "weread-worker", "--offline"]


def test_codesign_archives_and_sha256(tmp_path, monkeypatch):
    calls = []
    observed = {}

    def fake_run(cmd, **kwargs):
        calls.append((list(cmd), kwargs))
        if cmd[0] == "hdiutil":
            staging = Path(cmd[cmd.index("-srcfolder") + 1])
            observed["app"] = (staging / "WeReadDownloader.app").is_dir()
            observed["link"] = (staging / "Applications").is_symlink()
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(subprocess, "run", fake_run)
    app = tmp_path / "WeReadDownloader.app"
    app.mkdir()
    package_macos.sign_app(app)
    worker = app / "Contents" / "MacOS" / "WeReadWorker"
    assert [cmd for cmd, _ in calls] == [
        ["codesign", "--force", "--sign", "-", str(worker)],
        ["codesign", "--force", "--sign", "-", str(app)],
        ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)],
    ]
    assert all(kwargs.get("check") is True for _, kwargs in calls)

    calls.clear()
    dmg = tmp_path / "out" / "app.dmg"
    zip_path = tmp_path / "out" / "app.zip"
    package_macos.create_dmg(app, dmg)
    package_macos.create_zip(app, zip_path)
    assert calls[0][0][:2] == ["hdiutil", "create"]
    assert "-srcfolder" in calls[0][0]
    staging = calls[0][0][calls[0][0].index("-srcfolder") + 1]
    assert staging != str(app)
    assert observed["app"] is True
    if os.name != "nt":
        assert observed["link"] is True
    assert calls[0][0][-1] == str(dmg)
    assert calls[1][0] == [
        "ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", str(app), str(zip_path)]

    sample = tmp_path / "sample.bin"
    sample.write_bytes(b"abc")
    assert package_macos.sha256_file(sample) == hashlib.sha256(b"abc").hexdigest()


def test_verify_signature_invokes_codesign_check(monkeypatch, tmp_path):
    calls = []

    def fake_run(cmd, **kwargs):
        calls.append((list(cmd), kwargs))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(subprocess, "run", fake_run)
    app = tmp_path / "WeReadDownloader.app"
    verify_macos.verify_signature(app)
    assert calls[0][0] == [
        "codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)]
    assert calls[0][1]["check"] is True

    def failing_run(cmd, **kwargs):
        raise subprocess.CalledProcessError(1, cmd, "bad signature", "stderr")

    monkeypatch.setattr(subprocess, "run", failing_run)
    with pytest.raises(ValueError, match="codesign verification failed"):
        verify_macos.verify_signature(app)


def test_macho_architectures_parser():
    assert verify_macos.macho_architectures(_thin_macho("arm64")) == ["arm64"]
    assert verify_macos.macho_architectures(_thin_macho("x86_64")) == ["x86_64"]
    assert verify_macos.macho_architectures(_fat_macho("x86_64", "arm64")) == ["x86_64", "arm64"]
    with pytest.raises(ValueError, match="not a Mach-O"):
        verify_macos.macho_architectures(b"MZ" + b"\0" * 64)
    with pytest.raises(ValueError):
        verify_macos.macho_architectures(b"")


def test_verify_app_accepts_valid_bundle(tmp_path):
    version = sync_version.read_app_version()
    app = _make_app(tmp_path / "WeReadDownloader.app", version,
                    plugin=_write_plugin(tmp_path / "plugin"))
    result = verify_macos.verify_app(app, run_binaries=False)
    assert result["version"] == version
    assert result["bundle_id"] == "com.nianqianha.weread-downloader"
    assert result["architectures"] == {
        "WeReadDesktop": ["arm64"], "WeReadWorker": ["arm64"]}
    assert result["plugin_files"] == len(PLUGIN_MODULES)
    assert result["ran_binaries"] is False


@pytest.mark.parametrize("case", [
    "version", "bundle_id", "missing_worker", "wrong_arch", "not_macho",
    "empty_plugin", "missing_license", "missing_icon", "missing_png",
    "missing_plist_key", "credential_leak",
])
def test_verify_app_rejects_invalid_bundle(tmp_path, case):
    version = sync_version.read_app_version()
    plugin_root = tmp_path / "plugin"
    if case == "empty_plugin":
        plugin = _write_plugin(plugin_root, empty_module="content")
    else:
        plugin = _write_plugin(plugin_root)
    app = _make_app(tmp_path / "WeReadDownloader.app", version, plugin=plugin)
    resources = app / "Contents/Resources"
    macos = app / "Contents/MacOS"
    if case == "version":
        (app / "Contents/Info.plist").write_text(_info_plist_text("9.9.9"), encoding="utf-8")
        expected = "CFBundleShortVersionString"
    elif case == "bundle_id":
        (app / "Contents/Info.plist").write_text(
            _info_plist_text(version, bundle_id="com.example.wrong"), encoding="utf-8")
        expected = "CFBundleIdentifier"
    elif case == "missing_worker":
        (macos / "WeReadWorker").unlink()
        expected = ""
    elif case == "wrong_arch":
        (macos / "WeReadWorker").write_bytes(_thin_macho("x86_64"))
        expected = "arm64"
    elif case == "not_macho":
        (macos / "WeReadDesktop").write_bytes(b"not a Mach-O binary")
        expected = "Mach-O"
    elif case == "empty_plugin":
        expected = "empty module"
    elif case == "missing_license":
        (resources / "LICENSE").unlink()
        expected = ""
    elif case == "missing_icon":
        (resources / "AppIcon-Dark.icns").unlink()
        expected = ""
    elif case == "missing_png":
        (resources / "icon-dark.png").unlink()
        expected = "icon-dark.png"
    elif case == "missing_plist_key":
        plist = app / "Contents/Info.plist"
        plist.write_text(
            plist.read_text(encoding="utf-8").replace(
                "<key>NSPrincipalClass</key>\n\t<string>NSApplication</string>", ""),
            encoding="utf-8")
        expected = "NSPrincipalClass"
    else:
        leak = 'wr_' + 'skey = "' + 'A' * 12 + '"\n'
        (resources / "leak.txt").write_text(leak, encoding="utf-8")
        expected = "credential/privacy"
    with pytest.raises((OSError, ValueError)) as excinfo:
        verify_macos.verify_app(app, run_binaries=False)
    if expected:
        assert expected in str(excinfo.value)
    if case == "missing_worker":
        assert "WeReadWorker" in str(excinfo.value)
    if case == "missing_license":
        assert "LICENSE" in str(excinfo.value)
    if case == "missing_icon":
        assert "AppIcon-Dark.icns" in str(excinfo.value)


@pytest.mark.skipif(os.name == "nt", reason="POSIX execute bits")
def test_verify_app_requires_executable_bits(tmp_path):
    version = sync_version.read_app_version()
    app = _make_app(tmp_path / "WeReadDownloader.app", version,
                    plugin=_write_plugin(tmp_path / "plugin"))
    os.chmod(app / "Contents/MacOS/WeReadWorker", 0o644)
    with pytest.raises(ValueError, match="not executable"):
        verify_macos.verify_app(app, run_binaries=False)


def test_verify_app_runs_binaries_when_requested(tmp_path, monkeypatch):
    version = sync_version.read_app_version()
    app = _make_app(tmp_path / "WeReadDownloader.app", version,
                    plugin=_write_plugin(tmp_path / "plugin"))
    calls = []

    def fake_run(cmd, **kwargs):
        calls.append((list(cmd), kwargs))
        name = Path(cmd[0]).name
        return subprocess.CompletedProcess(cmd, 0, f"{name}@{version};\n", "")

    monkeypatch.setattr(subprocess, "run", fake_run)
    result = verify_macos.verify_app(app, run_binaries=True, scan_credentials=False)
    assert result["ran_binaries"] is True
    assert [cmd for cmd, _ in calls] == [
        [str(app / "Contents/MacOS/WeReadDesktop"), "--version"],
        [str(app / "Contents/MacOS/WeReadWorker"), "--version"],
    ]
    monkeypatch.setattr(
        subprocess, "run",
        lambda cmd, **kwargs: subprocess.CompletedProcess(cmd, 0, "wrong\n", ""))
    with pytest.raises(ValueError, match="--version failed"):
        verify_macos.verify_app(app, run_binaries=True, scan_credentials=False)


def test_verify_macos_cli(tmp_path):
    version = sync_version.read_app_version()
    app = _make_app(tmp_path / "WeReadDownloader.app", version,
                    plugin=_write_plugin(tmp_path / "plugin"))
    env = dict(os.environ, PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1")
    result = subprocess.run(
        [sys.executable, "-B", str(TOOLS / "verify_macos.py"),
         "--skip-run", "--skip-signature", str(app)],
        capture_output=True, encoding="utf-8", env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASS" in result.stdout

    (app / "Contents/Resources/LICENSE").unlink()
    result = subprocess.run(
        [sys.executable, "-B", str(TOOLS / "verify_macos.py"),
         "--skip-run", "--skip-signature", str(app)],
        capture_output=True, encoding="utf-8", env=env)
    assert result.returncode == 1
    assert "FAIL" in result.stdout
