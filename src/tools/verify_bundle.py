"""Validate Windows release components without launching them.

Default: pass the release root (both components required), or individual
WeReadDesktop / WeReadWorker directories. Native packages require manifests.
--binary-only checks unsigned x64 Rust PE files or their component directories
before packaging. Run verify_no_credentials.py separately in both cases.
--installer-sources also checks the release-fresh root against Inno Setup
inputs captured when packaging the worker. No compiled installer is needed.
Legacy PyInstaller components require readable archives and the original modules.
"""
import argparse
import hashlib
import json
import os
import re
import stat
import struct
import sys
from pathlib import Path

if __package__:
    from .sync_version import read_app_version
else:
    from sync_version import read_app_version

ROOT = Path(__file__).resolve().parents[2]
GUI = "WeReadDesktop"
WORKER = "WeReadWorker"
MANIFESTS = {GUI: ("gui-manifest.json", "WeReadDesktop (Rust GUI)"),
             WORKER: ("worker-manifest.json", "WeReadWorker (Rust)")}
PLUGIN = Path("kindle_data/03_插件源码与解压文件/weread.koplugin")
MODULES = ("crypto", "reader_state", "protocol", "annotation_source", "content", "annotations")
LICENSES = ("LICENSE", "THIRD_PARTY_LICENSES.txt")
COOKIE = b"MEI\x0c\x0b\x0a\x0b\x0e"


def native_component(data: bytes):
    """Recognize only the current unsigned MSVC outputs, never an archive overlay."""
    if len(data) < 64 or data[:2] != b"MZ" or COOKIE in data:
        return None
    pe = struct.unpack_from("<I", data, 60)[0]
    if pe < 64 or pe + 264 > len(data) or data[pe:pe + 4] != b"PE\0\0":
        return None
    machine, count, _, _, _, size, flags = struct.unpack_from("<HHIIIHH", data, pe + 4)
    if machine != 0x8664 or not 1 <= count <= 96 or size != 240 or flags & 0x2002 != 2:
        return None
    opt = pe + 24
    if struct.unpack_from("<H", data, opt)[0] != 0x20B:
        return None
    entry = struct.unpack_from("<I", data, opt + 16)[0]
    section_align, file_align = struct.unpack_from("<II", data, opt + 32)
    if section_align != 4096 or file_align != 512:
        return None
    image_size, cursor = struct.unpack_from("<II", data, opt + 56)
    subsystem = struct.unpack_from("<H", data, opt + 68)[0]
    table = opt + size
    if not table + count * 40 <= cursor <= len(data):
        return None
    sections = {}
    next_rva = section_align
    for i in range(count):
        offset = table + i * 40
        name, virtual, rva, length, raw = struct.unpack_from("<8sIIII", data, offset)
        name = name.rstrip(b"\0")
        if name in sections or not virtual or rva != next_rva or rva + virtual > image_size:
            return None
        next_rva = (rva + virtual + section_align - 1) & -section_align
        if length:
            if raw % file_align or length % file_align or raw != cursor or raw + length > len(data):
                return None
            cursor += length
        if name == b".text":
            attributes = struct.unpack_from("<I", data, offset + 36)[0]
            if not attributes & 0x20000000 or not rva <= entry < rva + min(length, virtual):
                return None
        sections[name] = (raw, min(length, virtual))
    if next_rva != image_size or cursor != len(data):
        return None
    if not {b".text", b".rdata", b".pdata", b".reloc"} <= sections.keys():
        return None
    pos, length = sections[b".rdata"]
    strings = data[pos:pos + length]
    if subsystem == 2 and b"WeReadDesktop failed to start" in strings and b"WeReadDownloader" in strings:
        return GUI
    if subsystem == 3 and b"VERIFY_SUMMARY ok=" in strings and b"--verify-exports" in strings:
        return WORKER
    return None


def checked_stat(path: Path):
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError(f"link or reparse point: {path}")
    if not (stat.S_ISREG(info.st_mode) or stat.S_ISDIR(info.st_mode)):
        raise ValueError(f"unexpected file type: {path}")
    return info


def checked_files(root: Path):
    """Walk without following links or suppressing directory read failures."""
    checked_stat(root)
    for item in root.iterdir():
        if stat.S_ISDIR(checked_stat(item).st_mode):
            yield from checked_files(item)
        else:
            yield item


def fingerprint(path: Path) -> dict:
    info = checked_stat(path)
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return {"size": info.st_size, "sha256": digest.hexdigest()}


def check_plugin(plugin: Path) -> int:
    count = sum(1 for _ in checked_files(plugin))
    for module in MODULES:
        path = plugin / "weread" / "lib" / (module + ".lua")
        if not path.read_text(encoding="utf-8-sig").strip():
            raise ValueError(f"empty module: {path}")
    return count


def check_version(name: str, data: bytes, *, previous=False) -> str:
    version = read_app_version()
    if previous:
        # A previous release must agree with its own complete manifest.
        match = re.search(name.encode("ascii") + rb"@(\d+\.\d+\.\d+);", data)
        if not match:
            raise ValueError("missing previous release marker")
        version = match[1].decode("ascii")
    markers = re.findall(rb"WeRead(?:Desktop|Worker)@[^;\x00]{1,64};", data)
    if set(markers) != {f"{name}@{version};".encode("ascii")}:
        raise ValueError(f"missing or inconsistent {name} version marker, expected {version}")
    return version


ICONS = ("packaging/assets/weread-app.ico", "packaging/assets/weread-project.ico")


def installer_inputs(required=False):
    """Snapshot optional installer inputs outside the two component trees."""
    result = {}
    for filename in LICENSES + ICONS:
        path = ROOT / filename
        try:
            for parent in reversed(path.relative_to(ROOT).parents):
                checked_stat(ROOT / parent)
            result[filename] = fingerprint(path)
        except FileNotFoundError:
            if required:
                raise
            continue
        if required and filename in ICONS:
            data = path.read_bytes()
            reserved, kind, count = struct.unpack_from("<HHH", data)
            if reserved or kind != 1 or not count or 6 + count * 16 > len(data):
                raise ValueError(f"invalid icon: {filename}")
            for i in range(count):
                size, offset = struct.unpack_from("<II", data, 14 + i * 16)
                if size < 8 or offset < 6 + count * 16 or offset + size > len(data):
                    raise ValueError(f"invalid icon entry: {filename}")
    return result


def check_installer(dist: Path):
    if dist.absolute() != ROOT / "release-fresh":
        raise ValueError("installer expects the repository release-fresh directory")
    iss = ROOT / "packaging/installer/WeReadDesktop.iss"
    checked_stat(iss.parent)
    checked_stat(iss)
    script = iss.read_text(encoding="utf-8-sig")
    sources = re.findall(r'(?im)^\s*Source:\s*"([^"]+)"\s*;\s*DestDir:\s*"([^"]+)"', script)
    expected = [(rf"..\..\release-fresh\{name}\*", rf"{{app}}\{name}") for name in (GUI, WORKER)]
    expected.append((r"..\assets\weread-app.ico", r"{app}\assets"))
    expected.extend((rf"..\..\{filename}", "{app}") for filename in LICENSES)
    setup = re.findall(r"(?im)^[ \t]*SetupIconFile[ \t]*=(.*)$", script)
    if sorted(sources) != sorted(expected) or setup != [r"..\assets\weread-project.ico"]:
        raise ValueError(f"unexpected installer sources in {iss}")
    inputs = installer_inputs(required=True)
    worker = dist / WORKER
    for filename in LICENSES:
        if fingerprint(worker / filename) != inputs[filename]:
            raise ValueError(f"worker license differs from installer source: {filename}")
    manifest = json.loads((worker / MANIFESTS[WORKER][0]).read_text(encoding="utf-8"))
    if manifest.get("installer_sources") != inputs:
        raise ValueError("installer sources changed since packaging")


def manifest_for(dist: Path, name: str, data: bytes, *, packaging=False, previous=False) -> dict:
    version = check_version(name, data, previous=previous)
    files = {p.relative_to(dist).as_posix(): fingerprint(p)
             for p in sorted(checked_files(dist)) if p != dist / MANIFESTS[name][0]}
    fields = dict(product="WeReadDownloader", component=MANIFESTS[name][1],
                  version=version, executable=name + ".exe", files=files,
                  sha256=hashlib.sha256(data).hexdigest(), size=len(data))
    if name == WORKER:
        fields["plugin_files"] = check_plugin(dist / PLUGIN)
        for filename in LICENSES:
            if not (dist / filename).read_bytes().strip():
                raise ValueError(f"empty license: {filename}")
        if packaging:
            fields["installer_sources"] = installer_inputs()
    return fields


def unique_fields(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate manifest key: {key}")
        result[key] = value
    return result


# Modules each bundle must carry, by the name they are imported under.
#
# The distinction that matters: a bundle's ENTRY script is packed into the
# CArchive, not the PYZ, so it is looked for in both places. Modules reached
# only through the entry script's imports live in the PYZ.
#
# weread_core is deliberately absent from WeReadWorker: neither the worker nor
# the weread_desktop.py it loads by path imports it, so requiring it there would
# report a healthy bundle as broken.
REQUIRED = {
    "WeReadDesktop": ["desktop_app", "first_run", "weread_core", "weread_login"],
    "WeReadWorker": ["weread_worker", "weread_desktop", "weread_login", "unified_appendix"],
}


def _pyz_modules(exe: Path):
    """Names inside the PYZ embedded in a frozen exe."""
    from PyInstaller.archive.readers import CArchiveReader, ZlibArchiveReader
    import tempfile

    car = CArchiveReader(str(exe))
    member = next((n for n in car.toc if n.lower().endswith(".pyz")), None)
    if member is None:
        raise ValueError("missing PYZ archive")
    # the CArchive toc also names the entry script and the bootloader modules;
    # an entry script is packed there rather than in the PYZ, so it must be
    # accepted as present
    car_names = {n.split("/")[-1] for n in car.toc}
    data = car.extract(member)
    fd, tmp_name = tempfile.mkstemp(prefix="verify_", suffix=".pyz")
    tmp = Path(tmp_name)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)
    try:
        return set(ZlibArchiveReader(str(tmp)).toc), car_names
    finally:
        try:
            tmp.unlink()
        except OSError:
            pass


def _collected_modules(dist: Path):
    """Bare module names present as real .py files beside the bundle."""
    names = set()
    for base in (dist, dist / "_internal"):
        if not base.is_dir():
            continue
        for hit in base.glob("*.py"):
            names.add(hit.stem)
    return names


def verify(target: Path, binary_only=False, *, previous=False) -> tuple:
    """Return missing entries and their locations, raising on malformed inputs."""
    checked_stat(target)
    if binary_only and target.is_file():
        exe = target
        name = WORKER if exe.name == "weread-worker.exe" else exe.stem
    else:
        name = target.name
        exe = target / (name + ".exe")
    if name not in REQUIRED or exe.suffix.lower() != ".exe":
        raise ValueError(f"unknown component: {target}")
    checked_stat(exe)
    data = exe.read_bytes()
    if COOKIE in data and not binary_only and not previous:
        list(checked_files(target))
        in_pyz, in_car = _pyz_modules(exe)
        on_disk = _collected_modules(target)
        found = {}
        for module in REQUIRED[name]:
            for source, names in (("PYZ", in_pyz), ("CArchive", in_car), ("collected .py", on_disk)):
                if module in names:
                    found[module] = source
                    break
        return sorted(set(REQUIRED[name]) - found.keys()), found

    if native_component(data) != name:
        raise ValueError(f"invalid or unexpected native PE: {exe}")
    found = {name: "native PE"}
    if binary_only:
        check_version(name, data)
    else:
        expected = manifest_for(target, name, data, previous=previous)
        path = target / MANIFESTS[name][0]
        actual = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
        if not isinstance(actual, dict):
            raise ValueError(f"invalid manifest: {path}")
        missing = [k for k, v in expected.items()
                   if json.dumps(actual.get(k), sort_keys=True) != json.dumps(v, sort_keys=True)]
        found[path.name] = "manifest"
        return missing, found
    return [], found


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--binary-only", action="store_true")
    modes.add_argument("--installer-sources", action="store_true")
    parser.add_argument("targets", nargs="+", type=Path)
    args = parser.parse_args(argv[1:])
    failed = False
    for target in args.targets:
        components = [target]
        try:
            checked_stat(target)
            if target.is_dir() and target.name not in REQUIRED:
                if not args.binary_only and {p.name for p in target.iterdir()} != set(REQUIRED):
                    raise ValueError("expected exactly WeReadDesktop and WeReadWorker")
                components = [target / name for name in REQUIRED]
            elif args.installer_sources:
                raise ValueError("--installer-sources requires the release-fresh root")
        except (OSError, ValueError) as exc:
            print("FAIL", target, exc)
            failed = True
            continue
        valid = True
        for component in components:
            try:
                missing, found = verify(component, args.binary_only)
                if missing:
                    raise ValueError("missing or inconsistent: " + ", ".join(missing))
                print("PASS", component, found)
            except Exception as exc:
                print("FAIL", component, type(exc).__name__, exc)
                valid = False
                failed = True
        if valid and args.installer_sources:
            try:
                check_installer(target)
                print("PASS installer sources")
            except (OSError, ValueError, struct.error) as exc:
                print("FAIL installer sources", exc)
                failed = True
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
