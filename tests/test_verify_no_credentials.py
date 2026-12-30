"""The post-build credential gate must actually scan the build it is given."""
import subprocess
import sys
from pathlib import Path

TOOL = Path(__file__).resolve().parents[1] / "src" / "tools" / "verify_no_credentials.py"


def _run(root: Path):
    return subprocess.run([sys.executable, str(TOOL), str(root)],
                          capture_output=True, text=True,
                          encoding="utf-8", errors="replace")


def test_clean_bundle_passes(tmp_path):
    (tmp_path / "WeReadWorker").mkdir()
    (tmp_path / "WeReadWorker" / "app.py").write_text("print('ok')", encoding="utf-8")
    result = _run(tmp_path)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "scanned 1 payloads" in result.stdout
    assert "CLEAN" in result.stdout


def test_credential_file_is_reported(tmp_path):
    (tmp_path / "session-cookies.json").write_text("{}", encoding="utf-8")
    result = _run(tmp_path)
    assert result.returncode == 1
    assert "FOUND:" in result.stdout and "REVIEW NEEDED" in result.stdout


def test_missing_bundle_fails_loudly_instead_of_passing(tmp_path):
    # The old default was release-qrlogin, which had been deleted: rglob scanned
    # nothing and the gate printed CLEAN. A missing root must be an error.
    result = _run(tmp_path / "does-not-exist")
    assert result.returncode == 2
    assert "BUNDLE NOT FOUND" in result.stdout


def test_nested_archive_is_scanned(tmp_path):
    import io, zipfile
    inner = io.BytesIO()
    with zipfile.ZipFile(inner, "w") as z:
        z.writestr("data.txt", "token=" + "wrk-" + "A" * 16)
    outer = tmp_path / "bundle.zip"
    with zipfile.ZipFile(outer, "w") as z:
        z.writestr("inner.zip", inner.getvalue())
    result = _run(tmp_path)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "REVIEW NEEDED" in result.stdout
    assert "bundle.zip:inner.zip:data.txt" in result.stdout


def _synthetic_lua():
    return (
        "local function retrieve_sample(field) return field end\n"
        "local wr_ticket = retrieve_sample('demo')\n"
        "local wr_wrpa = retrieve_sample('test')\n"
        "local synthetic_result = compute_sample()\n"
        "item.wr_skey = synthetic_result\n"
        "item.wr_vid = synthetic_result\n"
    )


def test_lua_expressions_are_distinguished_from_literals(tmp_path):
    source = tmp_path / "synthetic.lua"
    source.write_text(_synthetic_lua(), encoding="utf-8")
    assert _run(tmp_path).returncode == 0
    source.rename(tmp_path / "synthetic.txt")
    result = _run(tmp_path)
    assert result.returncode == 1
    assert "4 secret-shaped hits" in result.stdout


def test_lua_only_exempts_proven_assignment_spans(tmp_path):
    source = tmp_path / "other.lua"
    # Use the same identifier as a literal here and as a variable above.
    quoted_identifier = '"synthetic_result"'
    unsafe = (
        f"item.wr_skey = {quoted_identifier}\n"
        "local wr_ticket = 'retrieve_sample'\n"
        "item.wr_vid = 12345678\n"
        "item.wr_wrpa = unknown_identifier\n"
        "local wr_ticket = undeclared_fn('demo')\n"
        "local wr_ticket = retrieve_sample('wr_vid=98765432')\n"
        "local msg = [[\nitem.wr_vid = synthetic_result\n]]\n"
        "--[=[\nlocal wr_wrpa = retrieve_sample('test')\n]=]\n"
        "local wr_skey = retrieve_sample('wrk-" + "A" * 16 + "')\n"
    )
    source.write_text(_synthetic_lua() + unsafe, encoding="utf-8")
    result = _run(tmp_path)
    assert result.returncode == 1
    assert "9 secret-shaped hits" in result.stdout
    assert "98765432" not in result.stdout and "synthetic_result" not in result.stdout


def test_lua_fake_declarations_do_not_suppress_hits(tmp_path):
    source = tmp_path / "declarations.lua"
    source.write_text(
        "-- local function fictional_source() end\n"
        "local wr_ticket = fictional_source()\n"
        "local text = [=[\nlocal synthetic_result = compute_sample()\n]=]\n"
        "item.wr_skey = synthetic_result\n"
        "local direct_literal = 'sample'\n"
        "item.wr_vid = direct_literal\n",
        encoding="utf-8",
    )
    result = _run(tmp_path)
    assert result.returncode == 1
    assert "3 secret-shaped hits" in result.stdout


def test_reassigned_lua_variable_is_not_exempt(tmp_path):
    (tmp_path / "shadow.lua").write_text(
        "local intermediate_value = read_sample()\n"
        "intermediate_value = 'example'\n"
        "entry.wr_skey = intermediate_value\n",
        encoding="utf-8",
    )
    result = _run(tmp_path)
    assert result.returncode == 1
    assert "1 secret-shaped hits" in result.stdout
