# -*- coding: utf-8 -*-
"""Post-build gate: no credentials or secret literals may ship.

The worker bundle deliberately ships the Kindle plugin's Lua *source* under
kindle_data, so a bare ".lua" is not evidence of a leak. What matters is:
  1. no stored state file (session-cookies.json / weread-live-settings.lua),
  2. no secret-shaped literal in the launcher or in any shipped data file.
"""
import os
import re
import sys
import tempfile
from pathlib import Path

from verify_bundle import GUI, WORKER, checked_files, native_component

sys.stdout.reconfigure(encoding="utf-8", errors="replace")
# 默认检查当前构建目录。以前写死 release-qrlogin —— 那个目录早在 1.0.4 之前就
# 删了，脚本扫 0 个文件仍然报 CLEAN，等于这道发布门禁从未真正执行过。
ROOT = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("release-fresh")
if not ROOT.is_dir():
    print("BUNDLE NOT FOUND:", ROOT)
    print("  usage: python tools/verify_no_credentials.py [dist-dir]")
    sys.exit(2)

BANNED_NAMES = ("session-cookies", "weread-live-settings", ".env", "credential")
print("--- stored credential state in bundle (must be none) ---")
leaked = []
try:
    files = list(checked_files(ROOT))
except (OSError, ValueError) as exc:
    print("INCONCLUSIVE:", exc)
    sys.exit(1)
for path in files:
    if path.is_file() and any(b in path.name.lower() for b in BANNED_NAMES):
        leaked.append(path)
        print("  FOUND:", path.relative_to(ROOT))
if not leaked:
    print("  none")

PATTERNS = {
    "wrk- api key": rb"wrk-[A-Za-z0-9_\-]{12,}",
    "wr_skey value": rb"wr_skey[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9%_\-]{12,}",
    "wr_sk value": rb"wr_sk[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9%_\-]{12,}",
    "wr_ticket value": rb"wr_ticket[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9%_\-]{12,}",
    "wr_wrpa value": rb"wr_wrpa[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9%_\-]{12,}",
    "wr_vid value": rb"wr_vid[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9_\-]{6,}",
    "wr_rt value": rb"wr_rt[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9%_\-]{12,}",
    "accessToken value": rb"accessToken[\"']?\]?\s*[:=]\s*[\"']?[A-Za-z0-9_\-]{16,}",
    "private key block": rb"-----BEGIN [A-Z ]*PRIVATE KEY-----",
}
print("--- secret-shaped literals ---")
total = 0
scanned = 0
scanned_bytes = 0
inconclusive = False
MAX_FILE_BYTES = 64 * 1024 * 1024
MAX_TOTAL_SCAN_BYTES = 512 * 1024 * 1024
ARCHIVE_LIKE_SUFFIXES = (".7z", ".rar", ".bz2", ".xz", ".zst", ".cab", ".msi", ".egg")


def _native(label, data):
    filename = re.split(r"[:/\\]", label)[-1].lower()
    expected = {"wereaddesktop.exe": GUI, "wereadworker.exe": WORKER,
                "weread-worker.exe": WORKER}.get(filename)
    if expected and native_component(data) == expected:
        return expected
    return None


# Only exempt the identifier token of a proven Lua expression. Keep scanning
# the original bytes, including string contents, comments and call arguments.
_LUA_NON_CODE = re.compile(
    rb"""(?:--)?\[(=*)\[.*?(?:\]\1\]|\Z)|--[^\r\n]*"""
    rb"""|"(?:\\.|[^"\\])*(?:"|\Z)|'(?:\\.|[^'\\])*(?:'|\Z)""",
    re.DOTALL,
)
_LUA_DECL = re.compile(
    rb"local[ \t]+(?:function[ \t]+([A-Za-z_]\w*)[ \t]*\("
    rb"|([A-Za-z_]\w*)[ \t]*=[ \t]*[A-Za-z_]\w*[ \t]*\()"
)
_LUA_WRITE = re.compile(rb"(?:local[ \t]+)?([A-Za-z_]\w*)[ \t]*=(?!=)")
_LUA_ASSIGN = re.compile(
    rb"(local[ \t]+|[A-Za-z_]\w*\.)(wr_ticket|wr_wrpa|wr_skey|wr_vid)"
    rb"[ \t]*=[ \t]*([A-Za-z_]\w*)([ \t]*\(.*\))?"
)


def _lua_expression_spans(data):
    """Recognize local function calls and field copies of local call results."""
    if b"\x00" in data:
        return set()
    code = bytearray(data)
    for token in _LUA_NON_CODE.finditer(data):
        # Preserve byte positions and line boundaries. A placeholder cannot
        # turn a quoted value into an unquoted variable or a declaration.
        masked = re.sub(rb"[^\r\n]+", lambda part: b"#" * len(part[0]), token[0])
        code[token.start():token.end()] = masked
    functions, results, spans = set(), set(), set()
    for line in re.finditer(rb"(?m)^[ \t]*([^\r\n]*)", code):
        statement = line[1].rstrip()
        assignment = _LUA_ASSIGN.fullmatch(statement)
        if assignment:
            lhs, _, rhs, call = assignment.groups()
            if ((call and not lhs.endswith(b".") and rhs in functions)
                    or (not call and lhs.endswith(b".") and rhs in results)):
                spans.add((line.start(1) + assignment.start(2), line.start(1) + assignment.end(3)))
        # A later assignment can replace a previously computed value.
        write = _LUA_WRITE.match(statement)
        if write:
            functions.discard(write[1])
            results.discard(write[1])
        declaration = _LUA_DECL.match(statement)
        if declaration:
            if declaration[1]:
                functions.add(declaration[1])
            else:
                results.add(declaration[2])
    return spans


def scan_payload(label, data):
    global total, scanned, scanned_bytes, inconclusive
    scanned += 1
    scanned_bytes += len(data)
    if scanned_bytes > MAX_TOTAL_SCAN_BYTES:
        print("  INCONCLUSIVE: aggregate scanned bytes exceed limit")
        inconclusive = True
        return
    if _native(label, data) == GUI and b"WeReadDesktop@" not in data:
        # Rust joins adjacent labels into one byte string. Mask just the known
        # hint once, leaving the following cookie name available to the scanner.
        prefix = "不需要开开发者模式。".encode()
        suffix = "wr_skey扫码登录后自动填入".encode()
        data = data.replace(prefix + b"wrk-xxxxxxxxxxxx" + suffix, prefix + b" " + suffix, 1)
    expressions = None
    hits = {}
    for name, pattern in PATTERNS.items():
        for match in re.finditer(pattern, data):
            if label.lower().endswith(".lua") and name.startswith("wr_"):
                if expressions is None:
                    expressions = _lua_expression_spans(data)
                if match.span() in expressions:
                    continue
            hits[name] = hits.get(name, 0) + 1
    if hits:
        total += sum(hits.values())
        print("  LEAK?", label, hits)


MAX_MEMBER_BYTES = 64 * 1024 * 1024
MAX_ARCHIVE_DEPTH = 3


class _MemberTooLarge(Exception):
    pass


def _bounded_zlib_decompress(raw: bytes, limit: int) -> bytes:
    import zlib
    dec = zlib.decompressobj()
    out = dec.decompress(raw, limit + 1)
    if len(out) > limit or dec.unconsumed_tail:
        raise _MemberTooLarge
    if not dec.eof:
        raise ValueError("truncated compressed member")
    tail = dec.flush()
    if len(out) + len(tail) > limit:
        raise _MemberTooLarge
    return out + tail


def _extract_pyz_bounded(pyz, item: str) -> bytes:
    entry = pyz.toc.get(item)
    if entry is None:
        raise KeyError(item)
    typecode, offset, length = entry
    if length > MAX_MEMBER_BYTES:
        raise _MemberTooLarge
    if not length:
        return b""
    with open(pyz._filename, "rb") as fh:
        fh.seek(pyz._start_offset + offset)
        raw = fh.read(length)
    return _bounded_zlib_decompress(raw, MAX_MEMBER_BYTES)


def _extract_carchive_bounded(car, name: str) -> bytes:
    entry = car.toc.get(name)
    if entry is None:
        raise KeyError(name)
    offset, data_length, uncompressed_length, compression_flag, _typecode = entry
    if data_length > MAX_MEMBER_BYTES or uncompressed_length > MAX_MEMBER_BYTES:
        raise _MemberTooLarge
    with open(car._filename, "rb") as fh:
        fh.seek(car._start_offset + offset)
        raw = fh.read(data_length)
    if len(raw) != data_length:
        raise ValueError("truncated CArchive member")
    if compression_flag:
        raw = _bounded_zlib_decompress(raw, MAX_MEMBER_BYTES)
    if len(raw) != uncompressed_length:
        raise ValueError("wrong CArchive member length")
    return raw


ARCHIVE_SUFFIXES = (".zip", ".whl", ".pyz", ".gz", ".tgz", ".tar",
                    ".exe", ".pyd", ".dll")


def _suffix_for_nested(name: str, data: bytes) -> str:
    low = str(name).lower()
    if low.endswith(".tar.gz"):
        return ".tgz"
    for suffix in ARCHIVE_SUFFIXES:
        if low.endswith(suffix):
            return suffix
    if data.startswith(b"PK\x03\x04"):
        return ".zip"
    if data.startswith(b"\x1f\x8b"):
        return ".gz"
    if data[257:262] == b"ustar":
        return ".tar"
    return ".bin"


def _looks_like_archive(name: str, data: bytes) -> bool:
    low = str(name).lower()
    if low.endswith(ARCHIVE_SUFFIXES):
        return True
    return (data.startswith(b"PK\x03\x04")
            or data.startswith(b"\x1f\x8b")
            or data[257:262] == b"ustar")


def _read_zip_member(z, info, label):
    global inconclusive
    if info.is_dir():
        return None
    if info.file_size > MAX_MEMBER_BYTES:
        print("  INCONCLUSIVE: oversized archive member", label)
        inconclusive = True
        return None
    try:
        with z.open(info) as fh:
            data = fh.read(MAX_MEMBER_BYTES + 1)
    except Exception:
        print("  INCONCLUSIVE: unreadable archive member", label)
        inconclusive = True
        return None
    if len(data) > MAX_MEMBER_BYTES:
        print("  INCONCLUSIVE: oversized archive member", label)
        inconclusive = True
        return None
    return data


def _collect_nested(out, label, name, data, depth):
    global inconclusive
    if any(b in re.split(r"[:/\\]", str(name))[-1].lower() for b in BANNED_NAMES):
        leaked.append(label)
        print("  FOUND:", label)
    if str(name).lower().endswith(ARCHIVE_LIKE_SUFFIXES):
        print("  INCONCLUSIVE: unsupported container", label)
        inconclusive = True
        return
    if _native(label, data) or not _looks_like_archive(name, data):
        return
    if depth >= MAX_ARCHIVE_DEPTH:
        print("  INCONCLUSIVE: nested archive depth exceeded", label)
        inconclusive = True
        return
    suffix = _suffix_for_nested(name, data)
    if suffix == ".bin":
        print("  INCONCLUSIVE: unrecognised archive payload", label)
        inconclusive = True
        return
    fd, temp_name = tempfile.mkstemp(prefix="verify-nested-", suffix=suffix)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
        nested = archive_payloads(Path(temp_name), label=label, depth=depth + 1)
        if not nested:
            print("  INCONCLUSIVE: cannot unpack nested", label)
            inconclusive = True
        else:
            out.extend(nested)
    except Exception:
        print("  INCONCLUSIVE: nested archive failed", label)
        inconclusive = True
    finally:
        try:
            os.unlink(temp_name)
        except OSError:
            pass


def archive_payloads(path: Path, label=None, depth: int = 0):
    """Decompress PyInstaller and common archive containers, recursively."""
    global inconclusive
    import gzip
    import tarfile
    import zipfile
    rel = label if label is not None else str(path.relative_to(ROOT))
    suffix = path.suffix.lower()
    if suffix in (".zip", ".whl", ".pyz"):
        out = []
        if suffix == ".pyz":
            from PyInstaller.archive.readers import ZlibArchiveReader
            pyz = ZlibArchiveReader(str(path))
            for item in list(pyz.toc):
                try:
                    data = _extract_pyz_bounded(pyz, item)
                except _MemberTooLarge:
                    print("  INCONCLUSIVE: oversized PYZ member", "%s:%s" % (rel, item))
                    inconclusive = True
                    continue
                except Exception:
                    print("  INCONCLUSIVE: unreadable PYZ member", "%s:%s" % (rel, item))
                    inconclusive = True
                    continue
                member_label = "%s:%s" % (rel, item)
                out.append((member_label, data))
                _collect_nested(out, member_label, str(item), data, depth)
            return out
        try:
            with zipfile.ZipFile(path) as z:
                for info in z.infolist():
                    if info.is_dir():
                        continue
                    member_label = "%s:%s" % (rel, info.filename)
                    data = _read_zip_member(z, info, member_label)
                    if data is None:
                        continue
                    out.append((member_label, data))
                    _collect_nested(out, member_label, info.filename, data, depth)
        except zipfile.BadZipFile:
            print("  INCONCLUSIVE: bad zip archive", rel)
            inconclusive = True
        return out
    if suffix in (".gz", ".tgz"):
        with gzip.open(path, "rb") as fh:
            data = fh.read(MAX_MEMBER_BYTES + 1)
        if len(data) > MAX_MEMBER_BYTES:
            print("  INCONCLUSIVE: oversized gzip member", rel)
            inconclusive = True
            return []
        if not data:
            print("  INCONCLUSIVE: empty gzip member", rel)
            inconclusive = True
            return []
        out = [("%s:gz" % rel, data)]
        member = "member.tar" if suffix == ".tgz" else rel.rsplit(":", 1)[-1][:-3]
        _collect_nested(out, "%s:gz" % rel, member, data, depth)
        return out
    if suffix == ".tar":
        out = []
        try:
            with tarfile.open(path) as tf:
                for info in tf.getmembers():
                    if not info.isfile():
                        continue
                    member_label = "%s:%s" % (rel, info.name)
                    if info.size > MAX_MEMBER_BYTES:
                        print("  INCONCLUSIVE: oversized tar member", member_label)
                        inconclusive = True
                        continue
                    fh = tf.extractfile(info)
                    if fh is None:
                        inconclusive = True
                        continue
                    with fh:
                        data = fh.read(MAX_MEMBER_BYTES + 1)
                    if len(data) > MAX_MEMBER_BYTES:
                        print("  INCONCLUSIVE: oversized tar member", member_label)
                        inconclusive = True
                        continue
                    out.append((member_label, data))
                    _collect_nested(out, member_label, info.name, data, depth)
        except Exception:
            print("  INCONCLUSIVE: bad tar archive", rel)
            inconclusive = True
        return out
    if suffix not in (".exe", ".pyd", ".dll"):
        if suffix in ARCHIVE_LIKE_SUFFIXES:
            print("  INCONCLUSIVE: unsupported container", rel)
            inconclusive = True
        return []
    try:
        from PyInstaller.archive.readers import CArchiveReader
    except Exception:
        return None
    try:
        car = CArchiveReader(str(path))
    except Exception:
        return None
    out = []
    try:
        names = list(car.toc)
    except Exception:
        return None
    if not names:
        return None
    for name in names:
        try:
            data = _extract_carchive_bounded(car, name)
        except _MemberTooLarge:
            print("  INCONCLUSIVE: oversized CArchive member", "%s:%s" % (rel, name))
            inconclusive = True
            continue
        except Exception:
            print("  INCONCLUSIVE: unreadable CArchive member", "%s:%s" % (rel, name))
            inconclusive = True
            continue
        member_label = "%s:%s" % (rel, name)
        out.append((member_label, data))
        _collect_nested(out, member_label, str(name), data, depth)
    return out

for path in files:
    if not path.is_file():
        continue
    try:
        if path.stat().st_size > MAX_FILE_BYTES:
            print("  INCONCLUSIVE: oversized file", path.relative_to(ROOT))
            inconclusive = True
            continue
        data = path.read_bytes()
    except OSError:
        print("  INCONCLUSIVE: unreadable", path.relative_to(ROOT))
        inconclusive = True
        continue
    scan_payload(str(path.relative_to(ROOT)), data)
    if _native(path.name, data):
        continue
    try:
        payloads = archive_payloads(path)
    except Exception:
        payloads = None
    if payloads is None or (not payloads and path.suffix.lower() in ARCHIVE_SUFFIXES):
        print("  INCONCLUSIVE: cannot unpack", path.relative_to(ROOT))
        inconclusive = True
    else:
        for label, payload in payloads:
            scan_payload(label, payload)

print("  scanned %d payloads, %d secret-shaped hits" % (scanned, total))
if not scanned_bytes:
    print("  no scannable files found; refusing to report CLEAN")
verdict = scanned_bytes > 0 and not total and not leaked and not inconclusive
print("  VERDICT:", "CLEAN" if verdict else "REVIEW NEEDED")
sys.exit(0 if verdict else 1)
