"""Static Windows release gates, using synthetic files and no executable launches."""
import gzip
import io
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
from unittest.mock import patch
import zipfile

import pytest

ROOT = Path(__file__).resolve().parents[1]
GUI = "WeReadDesktop"
WORKER = "WeReadWorker"
PLUGIN = Path("03_插件源码与解压文件/weread.koplugin")
API_PLACEHOLDER = b"wrk-" + b"x" * 12
HINT = ("不需要开开发者模式。".encode() + API_PLACEHOLDER
        + "wr_skey扫码登录后自动填入".encode())


def _pe(name, extra=b"", version="1.2.3"):
    """Inert fixture with the section layout and strings checked by the tools."""
    data = bytearray(3072)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 128)
    struct.pack_into("<4sHHIIIHH", data, 128, b"PE\0\0", 0x8664, 4, 0, 0, 0, 240, 0x22)
    struct.pack_into("<H", data, 152, 0x20B)
    struct.pack_into("<I", data, 168, 4096)
    struct.pack_into("<II", data, 184, 4096, 512)
    struct.pack_into("<II", data, 208, 20480, 1024)
    struct.pack_into("<H", data, 220, 2 if name == GUI else 3)
    for i, section in enumerate((b".text", b".rdata", b".pdata", b".reloc")):
        struct.pack_into("<8sIIII", data, 392 + 40 * i, section, 512,
                         4096 * (i + 1), 512, 1024 + 512 * i)
    struct.pack_into("<I", data, 428, 0x60000020)
    strings = (b"WeReadDesktop failed to start: WeReadDownloader" if name == GUI
               else b"VERIFY_SUMMARY ok= --verify-exports")
    if version:
        strings += f"{name}@{version};".encode("ascii")
    strings += extra
    data[1536:1536 + len(strings)] = strings
    return bytes(data)


def _run(root, tool, *args, expected=0, overrides=None):
    env = dict(os.environ, PYTHONUTF8="1", WEREAD_KINDLE_ROOT=str(root),
               WEREAD_GUI_TARGET_DIR=str(root), WEREAD_CARGO_TARGET_DIR=str(root))
    env.pop("WEREAD_PLUGIN_DIR", None)
    for key, value in (overrides or {}).items():
        if value is None:
            env.pop(key, None)
        else:
            env[key] = str(value)
    result = subprocess.run([sys.executable, "-B", f"src/tools/{tool}.py", *args],
                            cwd=root, env=env, capture_output=True, encoding="utf-8")
    assert result.returncode == expected, result.stdout + result.stderr
    return result.stdout + result.stderr


@pytest.fixture
def project(tmp_path):
    for tool in ("verify_bundle", "verify_no_credentials", "sync_version",
                 "package_gui", "package_worker", "verify_wizard_runtime"):
        target = tmp_path / "src/tools" / (tool + ".py")
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / "src/tools" / target.name, target)

    def put(path, text):
        file = tmp_path / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(text.replace("\n", "\r\n").encode())

    put("src/weread/version.py", 'APP_VERSION = "1.2.3"\n')
    put("packaging/macos/Info.plist", """<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleShortVersionString</key><string>1.2.3</string>
<key>CFBundleVersion</key><string>1.2.3</string>
</dict></plist>
""")
    put("packaging/installer/WeReadDesktop.iss", r"""#define MyAppVersion "1.2.3"
[Setup]
SetupIconFile=..\assets\weread-project.ico
[Files]
Source: "..\..\release-fresh\WeReadDesktop\*"; DestDir: "{app}\WeReadDesktop";
Source: "..\..\release-fresh\WeReadWorker\*"; DestDir: "{app}\WeReadWorker";
Source: "..\assets\weread-app.ico"; DestDir: "{app}\assets";
Source: "..\..\LICENSE"; DestDir: "{app}"
Source: "..\..\THIRD_PARTY_LICENSES.txt"; DestDir: "{app}"
""")
    assets = tmp_path / "packaging/assets"
    assets.mkdir()
    for icon in ("weread-app.ico", "weread-project.ico"):
        (assets / icon).write_bytes(struct.pack("<HHH8xII", 0, 1, 1, 8, 22) + b"12345678")
    for crate, name in (("gui", "weread-desktop"), ("worker", "weread-worker")):
        stem = f"src/rust-{crate}/Cargo"
        fields = f'name = "{name}"\nversion = "1.2.3"\n'
        put(stem + ".toml", "[package]\n" + fields + '[dependencies.foo]\nversion = "5"\n')
        put(stem + ".lock", 'version = 4\n[[package]]\nname = "foo"\nversion = "5"\n'
            '[[package]]\n' + fields)
    for module in ("crypto", "reader_state", "protocol", "annotation_source", "content", "annotations"):
        put(PLUGIN / "weread/lib" / (module + ".lua"), "return {}")
    for license_name in ("LICENSE", "THIRD_PARTY_LICENSES.txt"):
        put(license_name, "synthetic")
    (tmp_path / "release").mkdir()
    (tmp_path / "release/WeReadDesktop.exe").write_bytes(_pe(GUI))
    (tmp_path / "release/weread-worker.exe").write_bytes(_pe(WORKER))
    return tmp_path


def test_version_check_is_read_only_and_sync_changes_only_local_packages(project):
    version = project / "src/weread/version.py"
    version.write_bytes(b'APP_VERSION = "1.2.4"\n')
    originals = {p: p.read_bytes() for p in project.rglob("*")
                 if p.suffix in (".lock", ".toml", ".iss", ".plist")}
    assert len(originals) == 6
    times = {p: p.stat().st_mtime_ns for p in originals}
    assert _run(project, "sync_version", "--check", expected=1).count("drift") == 6
    assert all(p.read_bytes() == data for p, data in originals.items())
    assert times == {p: p.stat().st_mtime_ns for p in originals}
    _run(project, "sync_version")
    for p, data in originals.items():
        assert p.read_bytes() == data.replace(b"1.2.3", b"1.2.4")
    _run(project, "sync_version", "--check")
    lock = project / "src/rust-gui/Cargo.lock"
    lock.write_bytes(lock.read_bytes().replace(b"1.2.4", b"1.2.3"))
    assert _run(project, "sync_version", "--check", expected=1).count("drift") == 1
    _run(project, "package_gui", "--skip-build", expected=1)


def test_malformed_lock_prevents_partial_update(project):
    (project / "src/rust-gui/Cargo.lock").write_bytes(b"version = 4")
    (project / "src/weread/version.py").write_bytes(b'APP_VERSION = "1.2.5"')
    _run(project, "sync_version", expected=1)
    assert b"1.2.3" in (project / "src/rust-worker/Cargo.toml").read_bytes()


def test_package_and_verify(project):
    _run(project, "verify_bundle", "--binary-only", "release/WeReadDesktop.exe",
         "release/weread-worker.exe")
    for tool in ("package_gui", "package_worker"):
        _run(project, tool, "--skip-build")
    dist = project / "release-fresh"
    _run(project, "verify_bundle", dist)
    _run(project, "verify_no_credentials", dist)
    assert "SKIP" in _run(project, "verify_wizard_runtime", expected=2)
    manifest = dist / GUI / "gui-manifest.json"
    original = manifest.read_bytes()
    for field in ("component", "version", "size", "sha256", "executable", "product"):
        changed = json.loads(original)
        changed[field] = "wrong"
        manifest.write_text(json.dumps(changed), encoding="utf-8")
        assert field in _run(project, "verify_bundle", dist, expected=1)
    manifest.unlink()
    _run(project, "verify_bundle", dist, expected=1)
    _run(project, "verify_bundle", "--binary-only", dist)
    manifest.write_bytes(original)
    worker = dist / WORKER
    for file in (worker / "LICENSE", worker / "THIRD_PARTY_LICENSES.txt",
                 worker / "kindle_data" / PLUGIN / "weread/lib/content.lua"):
        contents = file.read_bytes()
        file.write_bytes(b"")
        _run(project, "verify_bundle", dist, expected=1)
        file.write_bytes(contents)
    (worker / "kindle_data" / PLUGIN / "extra").write_bytes(b"more")
    assert "plugin_files" in _run(project, "verify_bundle", dist, expected=1)


def test_native_credentials_and_unknown_containers(project):
    directory = project / "payload"
    directory.mkdir()
    exe = directory / "WeReadDesktop.exe"
    for data in (b"", b"MZ", _pe(WORKER), _pe(GUI)[:-1], _pe(GUI) + b"overlay",
                 _pe(GUI, b"MEI\x0c\x0b\x0a\x0b\x0e"), _pe(GUI).replace(b".text", b".fake")):
        exe.write_bytes(data)
        _run(project, "verify_bundle", "--binary-only", exe, expected=1)
        _run(project, "verify_no_credentials", directory, expected=1)
    exe.write_bytes(_pe(GUI, HINT, version=None))
    _run(project, "verify_no_credentials", directory)
    exe.write_bytes(_pe(GUI, HINT + HINT, version=None))
    assert "LEAK?" in _run(project, "verify_no_credentials", directory, expected=1)
    for extra in (HINT, API_PLACEHOLDER, b"wrk-" + b"A" * 15, b"wr_skey=" + b"B" * 16):
        exe.write_bytes(_pe(GUI, extra))
        assert "LEAK?" in _run(project, "verify_no_credentials", directory, expected=1)
    exe.unlink()
    with zipfile.ZipFile(directory / "nested.zip", "w"):
        pass
    _run(project, "verify_no_credentials", directory, expected=1)
    with zipfile.ZipFile(directory / "nested.zip", "w") as z:
        z.writestr("dir/session-cookies.json", "{}")
        z.writestr("dir/WeReadDesktop.exe", _pe(GUI))
    assert "FOUND:" in _run(project, "verify_no_credentials", directory, expected=1)


def test_loose_python_files_cannot_rescue_broken_archive(project):
    directory = project / GUI
    directory.mkdir()
    for module in ("desktop_app", "first_run", "weread_core", "weread_login"):
        (directory / (module + ".py")).write_bytes(b"pass")
    (directory / "WeReadDesktop.exe").write_bytes(b"MZMEI\x0c\x0b\x0a\x0b\x0e")
    _run(project, "verify_bundle", directory, expected=1)


@pytest.mark.parametrize("tool,component,filename", [
    ("package_worker", WORKER, "weread-worker.exe"),
    ("package_gui", GUI, "WeReadDesktop.exe"),
])
def test_stale_release_never_replaces_existing_package(project, tool, component, filename):
    exe = project / "release" / filename
    old = project / "release-fresh" / component / "sentinel"
    old.parent.mkdir(parents=True)
    old.write_bytes(b"keep")
    for data in (_pe(component, version=None), _pe(component, version="1.2.30"),
                 _pe(component, b"WeReadWorker@9.8.7;")):
        exe.write_bytes(data)
        _run(project, tool, "--skip-build", expected=1)
        assert old.read_bytes() == b"keep"
        _run(project, "verify_bundle", "--binary-only", exe, expected=1)


@pytest.fixture
def distribution(project):
    for tool in ("package_gui", "package_worker"):
        _run(project, tool, "--skip-build")
    return project / "release-fresh"


def test_manifest_inventory(distribution):
    dist = distribution
    for component, manifest in ((GUI, "gui-manifest.json"), (WORKER, "worker-manifest.json")):
        root = dist / component
        files = json.loads((root / manifest).read_bytes())["files"]
        assert set(files) == {p.relative_to(root).as_posix() for p in root.rglob("*")
                              if p.is_file() and p.name != manifest}
        assert all(set(entry) == {"size", "sha256"} for entry in files.values())
    for root in (dist, dist / GUI, dist / WORKER):
        extra = root / "extra.txt"
        extra.write_bytes(b"extra")
        _run(dist.parent, "verify_bundle", dist, expected=1)
        extra.unlink()
    for path in (dist / WORKER / "LICENSE", dist / WORKER / "kindle_data" / PLUGIN / "weread/lib/crypto.lua"):
        original = path.read_bytes()
        path.write_bytes(b"x" * len(original))
        _run(dist.parent, "verify_bundle", dist, expected=1)
        path.unlink()
        _run(dist.parent, "verify_bundle", dist, expected=1)
        path.write_bytes(original)
    _run(dist.parent, "verify_bundle", dist)


def test_reparse_points_are_rejected_before_traversal(distribution):
    target = distribution.parent / "outside"
    target.mkdir()
    link = distribution / GUI / "junction"
    if os.name == "nt":
        import _winapi
        _winapi.CreateJunction(str(target), str(link))
    else:
        link.symlink_to(target, target_is_directory=True)
    try:
        for tool in ("verify_bundle", "verify_no_credentials"):
            assert "reparse point" in _run(distribution.parent, tool, distribution, expected=1)
    finally:
        if os.name == "nt":
            link.rmdir()
        else:
            link.unlink()


def test_installer_sources(distribution):
    root = distribution.parent
    args = ("verify_bundle", "--installer-sources", distribution)
    _run(root, *args)
    for filename in ("LICENSE", "THIRD_PARTY_LICENSES.txt", "packaging/assets/weread-app.ico",
                     "packaging/assets/weread-project.ico", "packaging/installer/WeReadDesktop.iss"):
        path = root / filename
        original = path.read_bytes()
        if filename.endswith(".iss"):
            path.write_bytes(original.replace(b"weread-app.ico", b"wrong.ico"))
        else:
            path.write_bytes(original[:-1] + b"!")
        _run(root, *args, expected=1)
        path.unlink()
        _run(root, *args, expected=1)
        path.write_bytes(original)
    _run(root, *args)


def test_gzip_text_and_tar_containers(project):
    folder = project / "payloads"
    folder.mkdir()
    tool = "verify_no_credentials"
    text = folder / "text.txt.gz"
    text.write_bytes(gzip.compress(b"hello"))
    _run(project, tool, folder)
    for data in (gzip.compress(b"wrk-" + b"A" * 16), gzip.compress(b"hello")[:-1],
                 gzip.compress(b""), b"bad"):
        text.write_bytes(data)
        _run(project, tool, folder, expected=1)
    text.unlink()
    for suffix in (".tar.gz", ".tgz"):
        path = folder / ("bundle" + suffix)
        path.write_bytes(gzip.compress(b"not a tar"))
        _run(project, tool, folder, expected=1)
        for name in ("clean.txt", "session-cookies.json"):
            with tarfile.open(path, "w:gz") as archive:
                info = tarfile.TarInfo(name)
                info.size = 2
                archive.addfile(info, io.BytesIO(b"{}"))
            _run(project, tool, folder, expected=int(name.endswith(".json")))
        path.unlink()


def test_explicit_plugin_precedence_and_no_implicit_fallback(project):
    direct = project / "explicit-plugin"
    shutil.copytree(project / PLUGIN, direct)
    (direct / "direct.txt").write_bytes(b"direct")
    args = (project, "package_worker", "--skip-build")
    _run(*args, overrides={"WEREAD_PLUGIN_DIR": direct})
    dest = project / "release-fresh" / WORKER
    assert (dest / "kindle_data" / PLUGIN / "direct.txt").read_bytes() == b"direct"
    for bad in (project / "missing", project / "release", project / "LICENSE"):
        assert "WEREAD_PLUGIN_DIR" in _run(*args, expected=1, overrides={"WEREAD_PLUGIN_DIR": bad})
    assert "WEREAD_PLUGIN_DIR" in _run(*args, expected=1, overrides={"WEREAD_KINDLE_ROOT": None})
    assert "overlaps output" in _run(*args, expected=1, overrides={
        "WEREAD_PLUGIN_DIR": dest / "kindle_data" / PLUGIN})
    assert (dest / "kindle_data" / PLUGIN / "direct.txt").is_file()
    _run(*args)
    assert not (dest / "kindle_data" / PLUGIN / "direct.txt").exists()


@pytest.mark.parametrize("tool,component", [("package_gui", GUI), ("package_worker", WORKER)])
def test_only_recognized_builds_and_empty_directories_can_be_replaced(project, tool, component):
    dist = project / "release-fresh" / component
    dist.mkdir(parents=True)
    args = (project, tool, "--skip-build")
    sentinel = dist / "mine.txt"
    sentinel.write_bytes(b"keep")
    _run(*args, expected=1)
    assert sentinel.read_bytes() == b"keep"
    sentinel.unlink()
    _run(*args)
    sentinel.write_bytes(b"keep")
    _run(*args, expected=1)
    assert sentinel.read_bytes() == b"keep"
    sentinel.unlink()
    exe = dist / (component + ".exe")
    valid = exe.read_bytes()
    exe.write_bytes(valid[:-1] + b"!")
    _run(*args, expected=1)
    assert exe.read_bytes() == valid[:-1] + b"!"
    exe.write_bytes(valid)
    (project / "src/weread/version.py").write_bytes(b'APP_VERSION = "1.2.4"')
    _run(project, "sync_version")
    source = project / "release" / ("weread-worker.exe" if component == WORKER else exe.name)
    source.write_bytes(_pe(component, version="1.2.4"))
    _run(*args)
    assert exe.read_bytes() == source.read_bytes()
    assert list(dist.parent.iterdir()) == [dist]


def test_failed_privacy_gate_preserves_previous_worker(project):
    args = (project, "package_worker", "--skip-build")
    _run(*args)
    dest = project / "release-fresh" / WORKER
    before = {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in dest.rglob("*") if p.is_file()}
    (project / PLUGIN / "session-cookies.json").write_bytes(b"{}")
    assert "REVIEW NEEDED" in _run(*args, expected=1)
    assert before == {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in dest.rglob("*") if p.is_file()}
    assert list(dest.parent.iterdir()) == [dest]
    isolated = {"WEREAD_PLUGIN_DIR": project / "missing", "WEREAD_KINDLE_ROOT": None,
                "WEREAD_PRIVATE": project / "does-not-exist"}
    _run(project, "verify_bundle", dest, overrides=isolated)
    _run(project, "verify_no_credentials", dest, overrides=isolated)
    manifest = json.loads((dest / "worker-manifest.json").read_bytes())
    for filename in (*manifest["files"], *manifest["installer_sources"]):
        assert not Path(filename).is_absolute() and ".." not in Path(filename).parts
    assert str(project) not in json.dumps(manifest, ensure_ascii=False).replace("\\\\", "\\")


@pytest.mark.skipif(os.name != "nt", reason="Windows MSVC flags")
@patch.dict(sys.modules)
def test_cargo_environment_is_inherited_without_running_cargo(project, monkeypatch):
    import importlib
    monkeypatch.syspath_prepend(str(project / "src/tools"))
    for key in ("WEREAD_GUI_TARGET_DIR", "WEREAD_CARGO_TARGET_DIR", "CL"):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setenv("CARGO_TARGET_DIR", str(project / "target"))
    monkeypatch.setenv("HTTPS_PROXY", "http://proxy.invalid")
    monkeypatch.setenv("WEREAD_CARGO_OFFLINE", "true")
    calls = []
    monkeypatch.setattr(shutil, "which", lambda name: "mock-cargo")
    monkeypatch.setattr(subprocess, "run", lambda cmd, **kw: calls.append((cmd, kw["env"])))
    for name in ("sync_version", "verify_bundle", "package_gui", "package_worker"):
        sys.modules.pop(name, None)
    for tool in ("package_gui", "package_worker"):
        module = importlib.import_module(tool)
        for flags, expected in (("", "/MD"), ("/O2", "/O2 /MD"), ("/MD /O2", "/MD /O2"),
                                ("/MT", "/MT")):
            monkeypatch.setenv("CL", flags)
            module.build()
            command, env = calls[-1]
            assert command[0] == "mock-cargo" and "--offline" in command
            assert env["CL"] == expected and os.environ["CL"] == flags
            assert env["CARGO_TARGET_DIR"] == str(project / "target")
            assert env["HTTPS_PROXY"] == "http://proxy.invalid"


@patch.dict(sys.modules)
def test_failed_swap_rolls_back_previous_package(project, monkeypatch):
    import importlib
    monkeypatch.syspath_prepend(str(project / "src/tools"))
    for name in ("sync_version", "verify_bundle", "package_gui"):
        sys.modules.pop(name, None)
    gui = importlib.import_module("package_gui")
    _run(project, "package_gui", "--skip-build")
    dist = project / "release-fresh" / GUI
    staged = project / "new" / GUI
    shutil.copytree(dist, staged)
    original = Path.rename

    def fail_install(self, destination):
        if self == staged:
            raise PermissionError("synthetic failure")
        return original(self, destination)

    monkeypatch.setattr(Path, "rename", fail_install)
    with pytest.raises(PermissionError, match="synthetic failure"):
        gui.replace_component(staged, dist)
    assert list(dist.parent.iterdir()) == [dist]
    _run(project, "verify_bundle", dist)


def test_installer_starts_app_as_original_user():
    text = (ROOT / "packaging" / "installer" / "WeReadDesktop.iss").read_text(encoding="utf-8-sig")
    assert "runasoriginaluser" in text
