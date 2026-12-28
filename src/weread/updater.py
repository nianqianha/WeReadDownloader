# -*- coding: utf-8 -*-
"""应用内自更新（GitHub Releases API，薄封装）。

设计要点：
- 不做"自写替换式更新器"。WeReadDownloader 装在 Program Files 下，自写写入
  会撞上写权限 + 单实例互斥体（WeReadDownloader-Graphics）+ 未签名 SmartScreen
  三道坑；而 Inno Setup 已经全部解决（重跑官方 Setup.exe 会用自己的 AppMutex
  关掉运行中的实例、覆盖文件、保留用户数据）。所以自更新 = "检测新版本 →
  下载官方 Setup.exe → 提权拉起它自己覆盖安装 → 自己退出"。
- 版本清单来源：GitHub Releases，三个源依次回退（2026-10-24 起）。实测这台机器的
  出口 IP 会撞上 api.github.com 未登录限额（每小时 60 次，403），所以：
    1. api.github.com/releases/latest —— 信息最全（tag/资产/说明）；
    2. github.com/.../releases/latest —— 网页 302 到 /tag/vX.Y.Z，不占 API 限额，
       安装包直链按固定资产名拼出；
    3. github.com/.../releases.atom —— XML feed，同样不限流；只认 vX.Y.Z 形态的
       tag（预发布后缀会被跳过，feed 最新在前）。
- 失败必须静默降级：三个源全挂才当"无更新"，绝不阻断下载主流程。
"""
from __future__ import annotations

import hashlib
import os
import re
import sys
import tempfile
from pathlib import Path
from urllib.parse import urlparse

if sys.version_info >= (3, 9):
    from importlib import resources
else:  # pragma: no cover
    import importlib.resources as resources  # type: ignore

import requests

# nianqianha/WeReadDownloader 是公开仓库，Releases 即现状分发渠道。
REPO_OWNER = "nianqianha"
REPO_NAME = "WeReadDownloader"
REPO_WEB = f"https://github.com/{REPO_OWNER}/{REPO_NAME}"
RELEASES_API = f"https://api.github.com/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest"
RELEASES_PAGE = f"{REPO_WEB}/releases/latest"     # 302 → /releases/tag/vX.Y.Z
RELEASES_ATOM = f"{REPO_WEB}/releases.atom"       # XML feed，不占 api.github.com 限额
SETUP_ASSET_NAME = "WeReadDownloader-Setup.exe"

# 语义化版本比较用的正则：容忍可选的 "v" 前缀与末尾的预发布后缀。
_VERSION_RE = re.compile(r"v?(\d+)\.(\d+)\.(\d+)")

_HEADERS = {"User-Agent": "WeReadDownloader-SelfUpdate"}


MAX_SETUP_BYTES = 256 * 1024 * 1024


def _setup_url_is_trusted(url: str) -> bool:
    try:
        parts = urlparse(url)
    except Exception:
        return False
    prefix = "/%s/%s/releases/download/" % (REPO_OWNER, REPO_NAME)
    suffix = "/" + SETUP_ASSET_NAME
    return (
        parts.scheme == "https"
        and parts.netloc.lower() == "github.com"
        and not parts.query
        and not parts.fragment
        and parts.path.startswith(prefix)
        and parts.path.endswith(suffix)
    )


def _parse_sha256_digest(raw) -> str | None:
    if not isinstance(raw, str) or not raw.startswith("sha256:"):
        return None
    hexpart = raw[7:].strip().lower()
    if len(hexpart) == 64 and all(c in "0123456789abcdef" for c in hexpart):
        return hexpart
    return None


def _file_sha256(path: Path) -> str | None:
    digest = hashlib.sha256()
    try:
        with open(path, "rb") as stream:
            for chunk in iter(lambda: stream.read(65536), b""):
                digest.update(chunk)
    except OSError:
        return None
    return digest.hexdigest()


def _setup_url_for(tag: str) -> str:
    """由 tag 拼出固定资产名的直链；资产名是发布契约，改名必须同步改这里。"""
    version = _normalize(tag)
    if version is None:
        return ""
    return "%s/releases/download/v%d.%d.%d/%s" % (
        REPO_WEB, version[0], version[1], version[2], SETUP_ASSET_NAME)


def _tag_from_url(url: str) -> str | None:
    """从 .../releases/tag/<tag> 形态的 URL 里取完整的稳定版 tag。

    必须整段匹配 vX.Y.Z：v1.0.6 这类纯 tag 才算数，v1.1.0-beta（预发布后缀）
    不认——回退源只提供正式发布，预发布交给 API 源去过滤。
    """
    tail = (url or "").rstrip("/").rsplit("/tag/", 1)[-1]
    if tail and re.fullmatch(r"v?\d+\.\d+\.\d+", tail):
        return tail
    return None



def _normalize(tag: str) -> tuple[int, int, int] | None:
    """从 tag/版本串里取出 (major, minor, patch)；无法解析返回 None。"""
    match = _VERSION_RE.search(tag or "")
    if not match:
        return None
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def is_newer(current: str, latest: str) -> bool:
    """latest 是否比 current 更新（语义化比较，归一化 'v' 前缀）。"""
    a, b = _normalize(current), _normalize(latest)
    if a is None or b is None:
        return False
    return b > a


def parse_release(payload: dict) -> dict | None:
    """把 GitHub release JSON 整理成 {version, setup_url, notes, prerelease}。

    解析不出可下载的安装包时返回 None（视作"无可用更新"）。
    """
    if not isinstance(payload, dict):
        return None
    tag = str(payload.get("tag_name") or payload.get("name") or "")
    version = _normalize(tag)
    if version is None:
        return None
    assets = payload.get("assets") or []
    setup_url = ""
    setup_sha256 = ""
    for asset in assets:
        if not isinstance(asset, dict):
            continue
        name = str(asset.get("name") or "")
        if name.lower() == SETUP_ASSET_NAME.lower():
            url = str(asset.get("browser_download_url") or "")
            digest = _parse_sha256_digest(asset.get("digest"))
            if digest and _setup_url_is_trusted(url):
                setup_url = url
                setup_sha256 = digest
                break
    if not setup_url or not setup_sha256:
        return None
    return {
        "version": f"{version[0]}.{version[1]}.{version[2]}",
        "raw_tag": tag,
        "setup_url": setup_url,
        "setup_sha256": setup_sha256,
        "notes": str(payload.get("body") or "").strip(),
        "prerelease": bool(payload.get("prerelease")),
        "draft": bool(payload.get("draft")),
    }


def _fetch_via_api(timeout: float) -> dict | None:
    """api.github.com 的 releases/latest：信息最全（notes/资产列表/prerelease 标记），
    但未登录限额只有每小时 60 次/出口 IP，共享网络下经常 403。"""
    try:
        resp = requests.get(RELEASES_API, timeout=timeout, headers={
            "Accept": "application/vnd.github+json",
            "User-Agent": "WeReadDownloader-SelfUpdate",
        })
        if resp.status_code != 200:
            return None
        payload = parse_release(resp.json())
        if payload is None:
            return None
        if payload.get("prerelease") or payload.get("draft"):
            return None
        payload["source"] = "api"
        return payload
    except Exception:
        return None


def fetch_latest(timeout: float = 8.0) -> dict | None:
    """查最新 Release；任何失败都静默返回 None（当"无更新"，不阻断主流程）。

    只接受 GitHub Release API 返回、带 sha256 digest 的正式版本；网页/atom
    回退源拿不到摘要，无法校验安装包，已禁用。
    """
    per_source = max(2.0, min(timeout, 6.0))
    try:
        payload = _fetch_via_api(per_source)
    except Exception:
        payload = None
    return payload


def download_setup(url: str, expected_sha256: str, dest: Path | None = None,
                   on_progress=None, timeout: float = 120.0) -> Path | None:
    """下载安装包并校验 SHA-256；不接受未校验的地址或不匹配的文件。"""
    expected = (expected_sha256 or "").strip().lower()
    if len(expected) != 64 or not all(c in "0123456789abcdef" for c in expected):
        return None
    if not _setup_url_is_trusted(url):
        return None
    target: Path | None = None
    created = False
    try:
        resp = requests.get(url, stream=True, timeout=timeout,
                            headers={"User-Agent": "WeReadDownloader-SelfUpdate"})
        resp.raise_for_status()
        total = int(resp.headers.get("content-length") or 0)
        if total > MAX_SETUP_BYTES:
            return None
        if dest is not None:
            target = Path(dest)
            fd = os.open(str(target), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            created = True
        else:
            for attempt in range(64):
                candidate = (Path(tempfile.gettempdir()) /
                             ("WeReadDownloader-Setup-%d-%s-%d.exe" %
                              (os.getpid(), os.urandom(8).hex(), attempt)))
                try:
                    fd = os.open(str(candidate), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                    target = candidate
                    created = True
                    break
                except FileExistsError:
                    continue
            if target is None:
                return None
        hasher = hashlib.sha256()
        done = 0
        with os.fdopen(fd, "wb") as stream:
            for chunk in resp.iter_content(chunk_size=1 << 16):
                if not chunk:
                    continue
                done += len(chunk)
                if done > MAX_SETUP_BYTES:
                    raise ValueError("installer too large")
                stream.write(chunk)
                hasher.update(chunk)
                if on_progress:
                    on_progress(done, total)
        if hasher.hexdigest() != expected:
            target.unlink(missing_ok=True)
            return None
        return target if target.exists() and target.stat().st_size > 0 else None
    except Exception:
        if target is not None and created:
            try:
                target.unlink(missing_ok=True)
            except OSError:
                pass
        return None


def _is_installed_under_program_files(exe_path: Path) -> bool:
    """判断当前 exe 是否在需要管理员权限的 Program Files 下。"""
    try:
        path = exe_path.resolve()
    except OSError:
        return False
    parts = [p.lower() for p in path.parts]
    triggers = ("program files", "programfiles", "program files (x86)")
    # 盘符之后的第一段目录若命中即视为 Program Files 区（兼容 C:/Program Files(x86)/...）。
    if len(parts) >= 2 and parts[1] in triggers:
        return True
    # 兜底：把整条路径当字符串再比一次（处理 "program files (x86)" 含空格的形态）。
    lowered = str(path).lower().replace("\\", "/")
    return any(("/" + t.replace(" ", " ") + "/") in lowered or lowered.endswith(t) for t in triggers)


def _authenticode_valid(path: Path) -> bool:
    """Require a trusted Windows Authenticode signature before execution."""
    if os.name != "nt":
        return False
    import ctypes
    from ctypes import wintypes

    class GUID(ctypes.Structure):
        _fields_ = [("Data1", wintypes.DWORD), ("Data2", wintypes.WORD),
                    ("Data3", wintypes.WORD), ("Data4", ctypes.c_ubyte * 8)]

    class WINTRUST_FILE_INFO(ctypes.Structure):
        _fields_ = [("cbStruct", wintypes.DWORD),
                    ("pcwszFilePath", wintypes.LPCWSTR),
                    ("hFile", wintypes.HANDLE),
                    ("pgKnownSubject", ctypes.c_void_p)]

    class WINTRUST_DATA(ctypes.Structure):
        _fields_ = [("cbStruct", wintypes.DWORD),
                    ("pPolicyCallbackData", ctypes.c_void_p),
                    ("pSIPClientData", ctypes.c_void_p),
                    ("dwUIChoice", wintypes.DWORD),
                    ("fdwRevocationChecks", wintypes.DWORD),
                    ("dwUnionChoice", wintypes.DWORD),
                    ("pFile", ctypes.POINTER(WINTRUST_FILE_INFO)),
                    ("dwStateAction", wintypes.DWORD),
                    ("hWVTStateData", wintypes.HANDLE),
                    ("pwszURLReference", wintypes.LPCWSTR),
                    ("dwProvFlags", wintypes.DWORD),
                    ("dwUIContext", wintypes.DWORD),
                    ("pSignatureSettings", ctypes.c_void_p)]

    guid = GUID(0x00AAC56B, 0xCD44, 0x11D0,
                (ctypes.c_ubyte * 8)(0x8C, 0xC2, 0x00, 0xC0,
                                     0x4F, 0xC2, 0x95, 0xEE))
    info = WINTRUST_FILE_INFO()
    info.cbStruct = ctypes.sizeof(WINTRUST_FILE_INFO)
    info.pcwszFilePath = str(path)
    info.hFile = None
    info.pgKnownSubject = None
    data = WINTRUST_DATA()
    data.cbStruct = ctypes.sizeof(WINTRUST_DATA)
    data.dwUIChoice = 2          # WTD_UI_NONE
    data.fdwRevocationChecks = 0  # WTD_REVOKE_NONE
    data.dwUnionChoice = 1        # WTD_CHOICE_FILE
    data.pFile = ctypes.pointer(info)
    data.dwStateAction = 0        # WTD_STATEACTION_IGNORE
    data.dwProvFlags = 0
    data.dwUIContext = 0
    data.pSignatureSettings = None
    try:
        result = ctypes.windll.wintrust.WinVerifyTrust(
            None, ctypes.byref(guid), ctypes.byref(data))
    except Exception:
        return False
    return result == 0


def _locked_installer_hash(path: Path):
    """Open with FILE_SHARE_READ only (no write/delete) and hash the handle."""
    if os.name != "nt":
        return None, _file_sha256(path)
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.windll.kernel32
    kernel32.CreateFileW.restype = wintypes.HANDLE
    kernel32.ReadFile.argtypes = [wintypes.HANDLE, ctypes.c_void_p,
                                  wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p]
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel32.CreateFileW(str(path), 0x80000000, 0x00000001, None, 3, 0x80, None)
    if handle in (None, ctypes.c_void_p(-1).value, 0xFFFFFFFFFFFFFFFF):
        return None, None
    hasher = hashlib.sha256()
    buf = ctypes.create_string_buffer(65536)
    read = wintypes.DWORD()
    try:
        while True:
            if not kernel32.ReadFile(handle, buf, 65536, ctypes.byref(read), None):
                kernel32.CloseHandle(handle)
                return None, None
            if read.value == 0:
                break
            hasher.update(buf.raw[:read.value])
    except Exception:
        kernel32.CloseHandle(handle)
        return None, None
    return int(handle), hasher.hexdigest()


def apply_update(setup_path: Path, expected_sha256: str) -> bool:
    """校验安装包散列（持有禁止写/删句柄）后再拉起官方 Setup.exe 覆盖安装。"""
    expected = (expected_sha256 or "").strip().lower()
    if len(expected) != 64 or not all(c in "0123456789abcdef" for c in expected):
        return False
    import ctypes
    from ctypes import wintypes
    handle, digest = _locked_installer_hash(Path(setup_path))
    if digest != expected or not _authenticode_valid(Path(setup_path)):
        if handle and os.name == "nt":
            ctypes.windll.kernel32.CloseHandle(handle)
        return False

    setup = str(setup_path)
    # /SILENT 后台覆盖；Inno 会用同一个 AppMutex 关掉运行中的实例并保留用户数据。
    params = "/SILENT"
    exe_dir = str(Path(setup).resolve().parent)
    need_admin = _is_installed_under_program_files(Path(sys.executable))
    if need_admin:
        # runas 提权；失败（用户拒绝）时 ShellExecute 返回 <= 32。
        result = ctypes.windll.shell32.ShellExecuteW(
            None, "runas", setup, params, exe_dir, 1)
        launched = result > 32
    else:
        result = ctypes.windll.shell32.ShellExecuteW(
            None, "open", setup, params, exe_dir, 1)
        launched = result > 32
    if handle and os.name == "nt":
        if launched:
            # Keep the lock held until process exit; sys.exit runs below.
            pass
        else:
            ctypes.windll.kernel32.CloseHandle(handle)
    if launched:
        # 让 Inno 的 CloseApplications 干净接管；本程序主动退出。
        sys.exit(0)
    return False
