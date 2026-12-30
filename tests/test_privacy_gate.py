"""Exercise the local privacy gate in disposable repositories without an index or commits."""
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

SOURCE = Path(__file__).resolve().parents[1] / "src/weread/privacy_gate.py"
FLAG = "--include-untracked"
TOKEN = "wrk-" + "Q" * 16


@pytest.fixture
def gate(tmp_path, monkeypatch):
    for key in list(os.environ):
        if key.startswith("GIT_"):
            monkeypatch.delenv(key)
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", os.devnull)
    monkeypatch.setenv("PYTHONUTF8", "1")
    root = tmp_path / "隔离 repo"
    root.mkdir()
    # A gitfile keeps the gate's existing branch-history check out of an
    # intentionally unborn test repository. All file listings use real Git.
    subprocess.run(["git", "init", "-q", "--separate-git-dir", str(tmp_path / "metadata")],
                   cwd=root, check=True)
    (root / ".gitignore").write_text(
        "weread-live-settings.lua\nsession-cookies.json\ncredentials.json\n.env\n"
        ".dev/\n*.ignored\nprivacy-gate.log\n__pycache__/\n/src/weread/privacy_gate.py\n", encoding="utf-8")
    script = root / "src/weread/privacy_gate.py"
    script.parent.mkdir(parents=True)
    shutil.copyfile(SOURCE, script)
    spec = importlib.util.spec_from_file_location("isolated_privacy_gate", script)
    pg = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(pg)
    return pg


def run_gate(pg, *args, expected=0):
    result = subprocess.run([sys.executable, "-B", pg.__file__, *args], cwd=pg.HERE,
                            capture_output=True, encoding="utf-8")
    assert result.returncode == expected, result.stdout + result.stderr
    assert TOKEN not in result.stdout + result.stderr
    assert TOKEN not in Path(pg.LOG).read_text(encoding="utf-8")
    return result.stdout


def test_optional_untracked_scan_with_real_git(gate):
    root = Path(gate.HERE)
    path = root / "含 空格" / "  新文件.custom"
    path.parent.mkdir()
    path.write_bytes(TOKEN.encode("utf-16-le"))
    run_gate(gate)
    output = run_gate(gate, FLAG, expected=1)
    assert "SECRET 含 空格/  新文件.custom" in output
    assert "files=2" in Path(gate.LOG).read_text(encoding="utf-8")
    assert not (root.parent / "metadata/index").exists()


def test_ignored_content_and_private_tree_are_not_read(gate, monkeypatch):
    root = Path(gate.HERE)
    (root / ".dev").mkdir()
    (root / ".dev/session-cookies.json").write_text(TOKEN, encoding="utf-8")
    (root / "ignore.ignored").write_text(TOKEN, encoding="utf-8")
    (root / "node_modules").mkdir()
    (root / "node_modules/sample.txt").write_text(TOKEN, encoding="utf-8")
    original = os.scandir

    def guard(path):
        assert ".dev" not in Path(path).relative_to(root).parts
        return original(path)

    with monkeypatch.context() as patch:
        patch.setattr(os, "scandir", guard)
        assert gate.check([], include_untracked=True) == ([], [])
    assert gate._file_count() == 2
    # Existing disk-only protections still apply to ignored credential names.
    (root / "credentials.json").write_text("{}", encoding="utf-8")
    assert "ON DISK" in run_gate(gate, FLAG, expected=1)


def test_same_path_size_and_artwork_restrictions(gate, monkeypatch):
    root = Path(gate.HERE)
    (root / "signing.pem").write_bytes(b"")
    (root / "outside.png").write_bytes(b"")
    (root / "design").mkdir()
    (root / "design/allowed.png").write_bytes(b"")
    (root / "big").write_bytes(b"0" * 1025)
    monkeypatch.setattr(gate, "MAX_BLOB_BYTES", 1024)
    problems, _ = gate.check([], include_untracked=True)
    assert "UNTRACKED credential file: signing.pem" in problems
    assert "UNTRACKED artwork (not ours): outside.png" in problems
    assert "OVERSIZE big (1025 bytes)" in problems
    assert not any("allowed.png" in issue for issue in problems)


def test_strict_still_blocks_reviewed_stubs(gate):
    (Path(gate.HERE) / "fixture.py").write_text('api_key = "' + "wrk-fake-readiness" + '"',
                                                encoding="utf-8")
    assert "STUB fixture.py" in run_gate(gate, FLAG)
    assert "STUB fixture.py" in run_gate(gate, FLAG, "--strict", expected=1)


def test_git_paths_preserves_newlines_and_whitespace(gate, monkeypatch):
    # Windows cannot create newline-bearing names on disk. Test Git's byte
    # protocol directly there and additionally use a real file on POSIX.
    name = "  新 名\nline.txt"
    if os.name != "nt":
        (Path(gate.HERE) / name).write_text(TOKEN, encoding="utf-8")
        assert "新 名?line.txt" in run_gate(gate, FLAG, expected=1)

    def listing(cmd, **kwargs):
        assert cmd[-4:] == ["ls-files", "--others", "--exclude-standard", "-z"]
        return subprocess.CompletedProcess(cmd, 0, name.encode() + b"\0   \0")

    monkeypatch.setattr(subprocess, "run", listing)
    assert gate.git_paths("ls-files", "--others", "--exclude-standard", "-z") == (0, [name, "   "])
    assert gate._display_safe(name) == "  新 名?line.txt"


def test_untracked_listing_failure_blocks_only_new_mode(gate, monkeypatch):
    original = gate.git_paths

    def listing(*args):
        return (1, []) if "--others" in args else original(*args)

    monkeypatch.setattr(gate, "git_paths", listing)
    assert gate.check([]) == ([], [])
    assert "UNAVAILABLE untracked file list" in gate.check([], include_untracked=True)[0]


def test_directory_link_is_never_opened(gate, monkeypatch):
    root = Path(gate.HERE)
    external = root.parent / "private"
    external.mkdir()
    (external / "data.txt").write_text(TOKEN, encoding="utf-8")
    (external / "credentials.json").write_text("{}", encoding="utf-8")
    link = root / "linked"
    if os.name == "nt":
        import _winapi
        _winapi.CreateJunction(str(external), str(link))
    else:
        link.symlink_to(external, target_is_directory=True)
    try:
        original = gate.git_paths

        def listing(*args):
            if "--others" in args:
                return 0, ["linked/data.txt", "linked", "../private/data.txt"]
            return original(*args)

        monkeypatch.setattr(gate, "git_paths", listing)
        problems, _ = gate.check([], include_untracked=True)
        assert len(problems) == 3
        assert all(issue.startswith("UNSAFE") for issue in problems)
    finally:
        if os.name == "nt":
            link.rmdir()
        else:
            link.unlink()


def test_existing_states_and_new_disk_only_state_are_scanned_once(gate, monkeypatch):
    root = Path(gate.HERE)
    (root / "existing").write_bytes(b"clean")
    (root / "fresh").write_text(TOKEN, encoding="utf-8")
    blobs = {"HEAD:existing": TOKEN.encode(), ":existing": b"clean"}
    calls = []

    def listing(*args):
        if "--others" in args:
            return 0, ["fresh", "fresh"]
        return 0, ["existing"]

    def size(spec):
        calls.append(spec)
        return len(blobs[spec])

    monkeypatch.setattr(gate, "git_paths", listing)
    monkeypatch.setattr(gate, "git_show", blobs.__getitem__)
    monkeypatch.setattr(gate, "git_size", size)
    problems, _ = gate.check([], include_untracked=True)
    assert calls == ["HEAD:existing", ":existing"]
    assert gate._file_count() == 2
    assert len(problems) == 2
    assert all(any("SECRET " + name in problem for problem in problems)
               for name in ("existing", "fresh"))
