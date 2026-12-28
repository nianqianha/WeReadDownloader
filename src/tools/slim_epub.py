#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Slim an already-exported EPUB by removing byte-identical images.

Why this exists: before 2026-10-22 the packer wrote every image entry it was
handed, and the same picture frequently arrived twice (once from the chapter
image archive, once from a remote URL), under two different names. Measured on
汉书 3300185594: 1569 image entries, 686 unique, 94 MB of duplicates inside a
198 MB EPUB.

New exports are deduplicated while packing; this tool fixes books that were
already built. It rewrites the image references in the XHTML to the file that is
kept, validates that every reference still resolves, and only then replaces the
original (atomically, through a temp file in the same directory).

    python tools/slim_epub.py "C:\\...\\书名 - full.epub" [--dry-run]

Exit codes: 0 when the file was slimmed (or already slim), 1 on error.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import posixpath
import re
import sys
import tempfile
import zipfile
from pathlib import Path

IMAGE_EXT = (".jpg", ".jpeg", ".png", ".gif", ".webp")
REF = re.compile(rb'\.\./images/([^"\' >]+)')


def _is_image(name: str) -> bool:
    return name.lower().endswith(IMAGE_EXT)


MAX_ENTRY_BYTES = 128 * 1024 * 1024
MAX_TOTAL_BYTES = 1024 * 1024 * 1024
MAX_ENTRIES = 20000


def _read_bounded(archive: zipfile.ZipFile, info: zipfile.ZipInfo,
                  limit: int = MAX_ENTRY_BYTES) -> bytes:
    if info.file_size > limit:
        raise RuntimeError("压缩包条目过大：%s（%d 字节）" % (info.filename, info.file_size))
    # Stream in chunks so a forged ZIP header cannot make us allocate a bomb.
    chunks = []
    total = 0
    with archive.open(info) as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            if total > limit:
                raise RuntimeError("压缩包条目解压后超过上限：%s" % info.filename)
            chunks.append(chunk)
    if total != info.file_size:
        raise RuntimeError("压缩包条目大小与声明不符：%s（声明 %d，实际 %d）"
                           % (info.filename, info.file_size, total))
    return b"".join(chunks)


def slim(epub: Path, dry_run: bool = False) -> int:
    before = epub.stat().st_size
    with zipfile.ZipFile(epub) as source:
        infos = [info for info in source.infolist() if not info.is_dir()]
        if len(infos) > MAX_ENTRIES:
            raise RuntimeError("EPUB 条目数超过上限")
        if sum(max(0, info.file_size) for info in infos) > MAX_TOTAL_BYTES:
            raise RuntimeError("EPUB 声明解压总量超过上限")
        keep: dict[str, str] = {}          # duplicate full path -> kept full path
        owner_by_hash: dict[str, str] = {}  # sha256 -> kept full path
        for info in infos:
            if not _is_image(info.filename):
                continue
            full = posixpath.normpath(info.filename)
            data = _read_bounded(source, info)
            digest = hashlib.sha256(data).hexdigest()
            owner = owner_by_hash.get(digest)
            if owner is None:
                owner_by_hash[digest] = full
            elif owner != full:
                keep[full] = owner
        if not keep:
            print("没有重复图片，%s 保持原样（%.1f MB）" % (epub.name, before / 1048576))
            return 0

        def rewrite(data: bytes, entry_name: str) -> bytes:
            base_dir = posixpath.normpath(
                posixpath.join(posixpath.dirname(entry_name), "../images"))

            def replaced(match: re.Match[bytes]) -> bytes:
                try:
                    ref = match.group(1).decode("utf-8")
                except UnicodeDecodeError:
                    return match.group(0)
                full = posixpath.normpath(posixpath.join(base_dir, ref))
                owner = keep.get(full)
                if not owner:
                    return match.group(0)
                rel = posixpath.relpath(owner, base_dir)
                return b"../images/" + rel.encode("utf-8")
            return REF.sub(replaced, data)

        fd, temp_name = tempfile.mkstemp(
            prefix=epub.name + ".", suffix=".slim.part", dir=str(epub.parent))
        temp = Path(temp_name)
        try:
            written = 0
            with os.fdopen(fd, "w+b") as stream:
                with zipfile.ZipFile(stream, "w") as target:
                    for info in infos:
                        name = info.filename
                        if _is_image(name) and posixpath.normpath(name) in keep:
                            continue  # duplicate of an entry written under another name
                        data = _read_bounded(source, info)
                        written += len(data)
                        if written > MAX_TOTAL_BYTES:
                            raise RuntimeError("EPUB 解压总量超过上限")
                        if name.lower().endswith((".xhtml", ".html", ".htm")):
                            data = rewrite(data, name)
                            target.writestr(name, data, compress_type=zipfile.ZIP_DEFLATED,
                                            compresslevel=1)
                        elif name == "mimetype":
                            target.writestr(name, data, compress_type=zipfile.ZIP_STORED)
                        elif _is_image(name):
                            target.writestr(name, data, compress_type=zipfile.ZIP_STORED)
                        else:
                            target.writestr(name, data, compress_type=info.compress_type)
                stream.flush()
                stream.seek(0)
                with zipfile.ZipFile(stream) as check:
                    if check.testzip() is not None:
                        raise RuntimeError("新文件自检失败（zip 损坏），原文件未改动")
                    entries = set(check.namelist())
                    missing = []
                    for name in entries:
                        if not name.lower().endswith((".xhtml", ".html", ".htm")):
                            continue
                        info = check.getinfo(name)
                        body = _read_bounded(check, info)
                        for match in REF.finditer(body):
                            ref = match.group(1).decode("utf-8", "replace")
                            target = posixpath.normpath(
                                posixpath.join(posixpath.dirname(name), "../images/" + ref))
                            if target not in entries:
                                missing.append("%s -> %s" % (name, ref))
                    if missing:
                        raise RuntimeError(
                            "改写后仍有 %d 处图片引用找不到目标，原文件未改动：%s"
                            % (len(missing), "; ".join(missing[:3])))
        except Exception:
            temp.unlink(missing_ok=True)
            raise

    after = temp.stat().st_size
    print("图片条目重复 %d 个：%.1f MB → %.1f MB（省 %.1f MB）"
          % (len(keep), before / 1048576, after / 1048576,
             (before - after) / 1048576))
    if dry_run:
        temp.unlink(missing_ok=True)
        print("--dry-run：只计算，不替换原文件")
        return 0
    os.replace(temp, epub)
    print("已替换：%s" % epub)
    return 0

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("epub", type=Path)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    if not args.epub.is_file():
        print("找不到文件：%s" % args.epub, file=sys.stderr)
        return 1
    try:
        return slim(args.epub, args.dry_run)
    except Exception as exc:
        print("失败：%s: %s" % (type(exc).__name__, exc), file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
