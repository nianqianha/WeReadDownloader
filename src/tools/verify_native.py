"""Smoke-test adjacent Windows GUI / Worker builds with synthetic, offline inputs."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile

from sync_version import read_app_version
from verify_bundle import GUI, MODULES, WORKER, verify


def sample(path: Path, broken: bool = False) -> None:
    """A minimal publication with a navigation document and one chapter."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w") as book:
        book.writestr("mimetype", "application/epub+zip")
        book.writestr("META-INF/container.xml", """<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>""")
        book.writestr("OPS/content.opf", """<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="uid">urn:example:offline</dc:identifier>
<dc:title>离线自检</dc:title><dc:language>zh</dc:language>
<meta property="dcterms:modified">2020-01-01T00:00:00Z</meta></metadata>
<manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
<item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/></manifest>
<spine><itemref idref="chapter"/></spine></package>""")
        book.writestr("OPS/nav.xhtml", """<html xmlns="http://www.w3.org/1999/xhtml"
xmlns:epub="http://www.idpf.org/2007/ops"><head><title>目录</title></head>
<body><nav epub:type="toc"><ol><li><a href="chapter.xhtml#first">第一章</a></li></ol></nav></body></html>""")
        if not broken:
            book.writestr("OPS/chapter.xhtml", """<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>第一章</title></head><body><h1 id="first">示例正文</h1></body></html>""")


def check_service(worker: Path, tmp: Path, env: dict) -> None:
    # --serve loads these modules at startup. Rejected requests must never
    # enter the export path or need a real plugin, session or remote service.
    plugin = tmp / "fixture"
    lib = plugin / "weread" / "lib"
    lib.mkdir(parents=True)
    for module in MODULES:
        (lib / f"{module}.lua").write_text("return {}\n", encoding="utf-8")
    requests = [
        {"id": 1, "cmd": "export", "args": {"bookId": "1001", "jobs": 2}},
        {"id": 2, "cmd": "export", "args": {"bookId": "1002", "jobs": "2"}},
        {"id": 3, "cmd": "quit"},
    ]
    result = subprocess.run(
        [str(worker), "--serve"], cwd=tmp, env={**env, "WEREAD_PLUGIN_DIR": str(plugin)},
        input="".join(json.dumps(request) + "\n" for request in requests),
        capture_output=True, timeout=30, check=True, encoding="utf-8",
    )
    frames = [json.loads(line) for line in result.stdout.splitlines()]
    # Python compares True, 1 and 1.0 as equal. The GUI requires JSON integers.
    for frame in frames:
        if not isinstance(frame, dict) or any(
            type(frame[key]) is not int for key in ("id", "code") if key in frame
        ):
            raise RuntimeError("invalid --serve response or non-integer ID/exit code")
    events = [(f.get("id"), f.get("event"), f.get("code")) for f in frames]
    if events != [
        (None, "ready", None),
        (1, "error", None), (1, "end", 2),
        (2, "error", None), (2, "end", 2),
        (3, "end", 0),
    ]:
        raise RuntimeError(f"unexpected --serve response sequence: {events}")
    for request, error in zip(requests, (frames[1], frames[3])):
        message = error.get("message")
        if (error.get("bookId") != request["args"]["bookId"]
                or not isinstance(message, str) or "jobs" not in message):
            raise RuntimeError("missing book ID or serial mode error in --serve response")
    print("PASS --serve rejected invalid jobs and accepted quit")


def check(root: Path) -> None:
    binaries = {}
    for name in (GUI, WORKER):
        directory = root / name
        verify(directory, binary_only=True)
        binaries[name] = directory / (name + ".exe")

    with tempfile.TemporaryDirectory(prefix="weread-native-") as work:
        tmp = Path(work)
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith("WEREAD_")}
        env.update(WEREAD_PRIVATE=str(tmp / "private"), LOCALAPPDATA=work, APPDATA=work)
        exports = tmp / "离线 样本"
        exports.mkdir()

        def run(name, *args, success=True):
            result = subprocess.run([str(binaries[name]), *args], cwd=work, env=env,
                                    capture_output=True, timeout=30, encoding="utf-8", errors="replace")
            if (result.returncode == 0) != success:
                raise RuntimeError(f"{name} {args}: {result.returncode} {result.stdout} {result.stderr}")
            return result.stdout.splitlines()

        for name in binaries:
            if run(name, "--version") != [f"{name}@{read_app_version()};"]:
                raise RuntimeError(f"{name} --version did not report the expected version")

        check_service(binaries[WORKER], tmp, env)
        for ok, fail in ((0, 0), (3, 0), (3, 1)):
            if ok == 3 and not fail:
                for number in range(ok):
                    sample(exports / f"示例书-{1000 + number}" / "示例.epub")
            if fail:
                sample(exports / "缺少章节-1004" / "异常.epub", broken=True)
            lines = run(WORKER, "--verify-exports", str(exports), success=not fail)
            summary = f"VERIFY_SUMMARY ok={ok} fail={fail}"
            if ([line for line in lines if line.startswith("VERIFY_SUMMARY")] != [summary]
                    or sum(line.startswith("VERIFY_FAIL ") for line in lines) != fail):
                raise RuntimeError(f"expected {summary}, got {lines}")
            print("PASS", summary)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="directory containing both component directories")
    check(parser.parse_args().root.absolute())
