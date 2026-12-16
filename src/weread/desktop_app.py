#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Beginner-friendly CustomTkinter GUI for WeRead desktop exports.

This process only draws the UI and talks to a separate hidden worker process
over UTF-8 stdio. It deliberately never imports the download engine, so the
GUI bundle stays free of LuaJIT/lxml and of any WeRead credentials.
"""
from __future__ import annotations

import io
import shutil
import json
import datetime
import os
import queue
import re
import subprocess
import sys
import threading
import time
import traceback
import tkinter as tk
from pathlib import Path
from tkinter import messagebox
from PIL import ImageTk

import requests
import customtkinter as ctk
from PIL import Image

import weread_login
import version as _version
import updater as _updater
SKILLS_URL = "https://weread.qq.com/r/weread-skills"
# Helpers from first_run, used by check_credentials_on_start() to say in the
# status bar what is missing, and by the inline credential card in the download
# panel. The wizard itself is no longer a startup gate: the main window always
# opens. first_run stays in the GUI bundle and is still declared as a
# hiddenimport in WeReadDesktop.spec -- see the comment there for why pyinstaller
# does not see the relative import on its own.
try:
    from .first_run import (_settings_path, _credentials_usable, _has_api_key,
                            _validate_creds, _build_settings_lua,
                            write_settings, _ensure_credentials_file)
except ImportError:
    from first_run import (_settings_path, _credentials_usable, _has_api_key,
                           _validate_creds, _build_settings_lua,
                           write_settings, _ensure_credentials_file)


class _AnnotationMode:
    """One row of the 标注 dropdown: what the worker should be asked for.

    The four choices are not degrees of one switch. `注释和想法` collects both into
    the book's end appendix (the form the reference EPUB uses); `注释` collects
    only the notes, `想法` only the thoughts; `纯正文` asks for neither.
    """

    __slots__ = ("label", "want_thoughts", "want_underlines", "appendix_scope")

    def __init__(self, label: str, want_thoughts: bool, want_underlines: bool,
                 appendix_scope: str | None) -> None:
        self.label = label
        self.want_thoughts = want_thoughts
        self.want_underlines = want_underlines
        self.appendix_scope = appendix_scope


# The single source of truth for the dropdown. The combobox values, the default
# and the worker flags are all derived from this tuple, because they used to be
# three separate literals that could drift apart -- that drift is exactly what
# broke the download button (W3).
_ANNOTATION_MODES = (
    _AnnotationMode("注释和想法", want_thoughts=True, want_underlines=True,
                    appendix_scope="both"),
    _AnnotationMode("注释", want_thoughts=False, want_underlines=True,
                    appendix_scope="notes"),
    _AnnotationMode("想法", want_thoughts=True, want_underlines=True,
                    appendix_scope="thoughts"),
    _AnnotationMode("纯正文", want_thoughts=False, want_underlines=False,
                    appendix_scope=None),
)
_DEFAULT_ANNOTATION_MODE = _ANNOTATION_MODES[0]

# 每个档位在界面上的后果，直接给用户看：附录有多大、会不会要划线。
# 提示与「译文」下拉同处一行，太长会把下拉挤出卡片右边缘（实测 1280 宽被截成
# 「双语（原文+译…」），所以这里只留最短能说明问题的说法，细节放到设置页。
_ANNOTATION_HINTS = {
    "注释和想法": "角标进正文，注释与想法收书末附录",
    "注释": "书末只附注释，不拉取想法",
    "想法": "书末只附想法，注角标照旧",
    "纯正文": "不要划线、注释和想法，体积最小",
}

# 译文：微信读书给外文书配的机器翻译就在正文里（每段原文后面跟一段
# class="wr-translation" 的译文），随书样式表却把它 display:none 藏起来，由
# 阅读器自己的开关决定显示哪一半。EPUB 没有那个开关，所以要问用户留哪一半。
# 名称刻意短：这一格与「标注方式」同处一行，宽标签会被自己的下拉框截断
# （实测「双语（原文＋译文）」在 120px 里显示成「双语（原文+译…」）。
_TRANSLATION_MODES = (
    ("双语", "bilingual", "原文与译文都留，译文解除隐藏"),
    ("仅译文", "translation", "只留译文，丢掉对应的原文段落"),
    ("仅原文", "original", "只留原文，丢掉译文"),
)
_DEFAULT_TRANSLATION = _TRANSLATION_MODES[0]

# 并发固定 1。GUI 上的并发选择器已删：实测 jobs>1 更容易触发 426 限流，而队列是
# 串行执行的、单本下载也没有并发收益。worker 仍接受 --jobs，只是不再由界面决定。
WORKER_JOBS = 1

# Every user-facing sentence about a worker line lives in weread_core so the
# web-mode server can reuse the exact same phrasing without pulling tkinter and
# PIL into its frozen bundle. Appending this directory is required because the
# test suite and verify_book2_e2e.py load this file by path, which -- unlike a
# normal import -- does not put its own directory on sys.path.
_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.append(str(_HERE))

from weread_core import (  # noqa: E402
    FALLBACK_ZH,
    FROZEN,
    LOG_DIR,
    OUTPUT,
    SEARCH_FIELDS,
    WORKER_NAME,
    book_detail_lines,
    card_rating_text,
    friendly_error,
    is_first_instance,
    load_ui_prefs,
    parse_book_info_message,
    parse_search_meta,
    parse_search_row,
    rating_text,
    redact_secrets,
    save_ui_prefs,
    worker_command,
)

# The refresh loop must never try to catch up on an unbounded burst: the worker
# can emit hundreds of lines at once (search rows, per-chapter download
# progress), and handling all of them in one main-thread pass blocks Tk long
# enough for Windows to report the window as unresponsive. The rest is picked
# up on the next 100 ms tick.
# The window title and the single-instance lookup: a second launch finds the
# running window by this exact caption and brings it forward.
#
# Display name stays Chinese on purpose -- the whole interface is Chinese, and
# switching only the caption to English makes the program look misinstalled.
# The English name lives where it belongs: the process, the install directory
# (WeReadDownloader) and the installer (AppName), all of which read the same
# constant so they cannot drift apart.
APP_TITLE = "WeReadDownloader"
PRODUCT_NAME = "WeReadDownloader"
SINGLE_INSTANCE_KEY = "WeReadDownloader-Graphics"

# 这些动作只读、几秒内结束，走常驻的 --serve 进程；导出和扫码登录各自需要
# 独立的进程（要能暂停/终止、要交互），继续按需起。
SERVICE_ACTIONS = frozenset({"auth", "shelf", "search", "book-info", "probe"})


def service_request_for(action: str, args: list[str]):
    """argv -> (cmd, args) for the service protocol; None when not serviceable."""
    if action not in SERVICE_ACTIONS:
        return None
    if "--check-auth" in args:
        return ("auth", {})
    if "--shelf" in args:
        return ("shelf", {})
    for flag, name in (("--search", "search"), ("--book-info", "book-info"),
                       ("--probe-book", "probe")):
        if flag in args:
            index = args.index(flag)
            value = args[index + 1] if index + 1 < len(args) else ""
            if name == "search":
                return ("search", {"keyword": value})
            payload = {"bookId": value}
            if "--probe-chapter" in args:
                chapter_at = args.index("--probe-chapter")
                if chapter_at + 1 < len(args):
                    payload["chapter"] = args[chapter_at + 1]
            return (name, payload)
    return None


class _ServiceClient:
    """One long-lived worker process, spoken to with framed JSON lines.

    Measured on this machine: every cold worker start costs ~1 s (LuaJIT boot
    plus the 3k-file plugin tree), and the GUI paid it for each search, detail
    lookup and auth check. This keeps one process warm and reuses it.

    Every failure path returns None so the caller can fall back to the old
    spawn-per-request behaviour; a broken service must never make the app
    unusable.
    """

    def __init__(self, log=print):
        self._process = None
        self._lock = threading.Lock()
        self._log = log

    def _kill_locked(self):
        process, self._process = self._process, None
        if process is None:
            return
        try:
            process.kill()
        except Exception:
            pass

    def _ensure_locked(self):
        process = self._process
        if process is not None and process.poll() is None:
            return process
        self._process = None
        command = worker_command(["--serve"])
        if command is None:
            return None
        env = os.environ.copy()
        # stdin AND stdout are UTF-8 in the protocol; without this the child
        # falls back to the console codepage (cp936 here) and a Chinese search
        # keyword arrives as mojibake.
        env["PYTHONIOENCODING"] = "utf-8"
        try:
            process = subprocess.Popen(
                command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
                errors="replace", bufsize=1, cwd=str(Path(command[0]).parent),
                env=env,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        except OSError as exc:
            self._log("[SERVICE] start failed: %s: %s" % (type(exc).__name__, exc))
            return None
        # First line is the readiness record: the Lua runtime is already up, so
        # the first real request does not pay for it.
        stream = getattr(process, "stdout", None)
        if stream is None:
            try:
                process.kill()
            except Exception:
                pass
            return None
        try:
            ready = json.loads(stream.readline() or "{}")
        except (OSError, ValueError, AttributeError):
            ready = {}
        if ready.get("event") != "ready":
            try:
                process.kill()
            except Exception:
                pass
            return None
        self._process = process
        return process

    def warm(self):
        """Start the worker before the first click; safe to call on a thread."""
        with self._lock:
            return self._ensure_locked() is not None

    def request(self, request_id, command, arguments, on_line):
        """Send one request; returns the exit code, None when no service is available."""
        with self._lock:
            process = self._ensure_locked()
            if process is None:
                return None
            payload = json.dumps({"id": request_id, "cmd": command, "args": arguments},
                                 ensure_ascii=False)
            try:
                process.stdin.write(payload + "\n")
                process.stdin.flush()
            except (OSError, ValueError):
                self._kill_locked()
                return None
            while True:
                try:
                    raw = process.stdout.readline()
                except (OSError, ValueError):
                    raw = ""
                if not raw:
                    self._kill_locked()
                    on_line("FAILED WorkerUnavailable 常驻下载组件意外退出")
                    return -1
                try:
                    message = json.loads(raw)
                except ValueError:
                    continue
                if message.get("id") != request_id:
                    continue
                if "line" in message:
                    on_line(str(message["line"]))
                    continue
                if message.get("event") == "end":
                    return int(message.get("code", 1))

    def shutdown(self):
        with self._lock:
            process = self._process
            self._process = None
            if process is None:
                return
            try:
                process.stdin.write('{"cmd": "quit"}\n')
                process.stdin.flush()
            except Exception:
                pass
            try:
                process.wait(timeout=1.5)
            except Exception:
                try:
                    process.kill()
                except Exception:
                    pass

# Type scale. The console voice is the OS UI sans at every size -- the old
# serif display face was part of the editorial look and is gone with it.
SANS = "Microsoft YaHei UI"
MONO = "Cascadia Mono"

MAX_EVENTS_PER_TICK = 200

# Log a stall marker when the main thread is blocked this long, so a real
# session produces the evidence instead of a reconstruction. Windows shows
# "(未响应)" at roughly five seconds, so 2000 ms still catches the run-up to it
# while tolerating a loaded machine: with the 1200 ms bar, ordinary ticks on a
# busy desktop measured 1.2-1.3 s and the marker fired on healthy sessions --
# exactly the noise that made the 02:27 suspend unreadable.
STALL_LOG_MS = 2000.0

# Wall time this process was not on the CPU before we call the gap a sleep. The
# machine suspending itself is not a defect and shows up in the log as gaps of
# 26-96 s with blocked=0ms and an empty queue, which is what a real freeze does
# not look like.
RESUME_MIN_MS = 2000.0

# Result cards per page. Repainting a CTkScrollableFrame costs roughly 80 ms per
# child widget on the main thread, so keeping a page small is what stops a long
# result list from freezing the window.
RESULTS_PER_PAGE = 6


def _font(size: int, weight: str = "normal", family: str = SANS) -> ctk.CTkFont:
    """The single place a font is created, so the type scale stays coherent."""
    return ctk.CTkFont(family=family, size=size, weight=weight)


def _widget_scale(widget) -> float:
    """CTk 控件实际用的缩放倍率（系统 DPI × 手动 widget_scaling）。

    canvas 自绘内容不走 CTk 的缩放管线：CTkFont 的 size 是「与缩放无关的像素」，
    只有 CTk 控件绘制自己时才乘这个倍率（scaling_base_class._apply_font_scaling），
    canvas.create_text 拿到的是未缩放字体，几何常量更是裸整数——这就是 issue #94
    里画布内容在高 DPI 下偏小偏挤、连文字也偏小的根源。CTk 控件统一用
    get_widget_scaling 缩自己，画布乘同一个数才与邻居对齐；读不到时按 1.0 画。
    """
    try:
        return float(ctk.ScalingTracker.get_widget_scaling(widget)) or 1.0
    except Exception:
        return 1.0


def _decode_cover(payload: bytes, box: tuple):
    """Decode a cover at display size, not at source size.

    WeRead serves covers up to a few thousand pixels tall. Decoding one at full
    resolution costs ~220 ms and yields a 25 MB bitmap, while CTkImage only
    scales at draw time -- so the oversized bitmap is what gets retained.
    draft() lets libjpeg decode straight to a smaller size, and thumbnail()
    then makes that reduction real, which is what keeps the UI responsive and
    the cache small.
    """
    image = Image.open(io.BytesIO(payload))
    image.draft("RGB", box)  # no-op for non-JPEG, which is fine
    image = image.convert("RGB")
    image.thumbnail(box, Image.LANCZOS)
    return image


def _covers_box(image, box) -> bool:
    """Is this decoded cover already large enough for `box`?

    The cache stores one downsized image per URL, but the card slot and the
    detail slot want different sizes, so a cache hit is only reusable when it
    was decoded for a slot at least this large. Comparing against the long edge
    keeps this correct for portrait and landscape art alike -- a 2400x3600 cover
    decoded for the 54x76 card slot comes out 51x76, and asking whether 51
    reaches 96 would wrongly reject a perfectly good detail image.
    """
    if image is None:
        return False
    return max(image.size) >= max(box)


def describe_omissions(report, compact: bool = False) -> str:
    """Plain-language statement of what a finished book is missing.

    The downloader keeps the prose when an accessory is unavailable, so the
    book is usable -- but a reader who is never told that images or highlights
    went missing will assume the book is whole. Returns "" only when nothing
    was actually lost.

    `compact` is the one-line form for the status bar. The full paragraph is
    three wrapped lines, and the status bar sits directly above the task buttons
    in a packed column: at the default window height that growth pushed 退出登录 /
    查看技术日志 / 打开下载目录 below the bottom of the window, where they were
    laid out at full size but could not be clicked. The dialog and the log file
    still carry the whole statement.
    """
    if not isinstance(report, dict):
        return ""
    paragraphs, shorts = [], []
    images = int(report.get("images_dropped") or 0)
    markers = report.get("images_dropped_note_markers")
    if markers is None:
        # 旧 manifest 没有这个字段：从示例反推。示例全是 note.png 时说明丢的
        # 只是每章一个的「注」角标，不是插图。
        samples = [str(item) for item in (report.get("dropped_image_examples") or [])]
        markers = images if (images and samples
                             and all("note.png" in item.lower() for item in samples)) else 0
    markers = min(int(markers or 0), images)
    real_images = images - markers
    chapters = int(report.get("chapters_with_dropped_images") or 0)
    if real_images:
        paragraphs.append("插图 %d 张未能取回（分布在 %d 章，微信读书已删除原图）。"
                          % (real_images, chapters))
        shorts.append("%d 张插图无法取回" % real_images)
    if markers:
        location = "注文已收在书末附录。" if report.get("notes_in_appendix") else "注文的可读性需在阅读器中确认。"
        paragraphs.append("注角标图标 %d 处无法取回（每章一个 note.png）；%s" % (markers, location))
        shorts.append("%d 处注角标图标无法取回" % markers)
    archive_chapters = int(report.get("chapters_with_missing_archive") or 0)
    if archive_chapters:
        paragraphs.append("另有 %d 章的插图包无法下载（微信读书接口返回错误），"
                          "该章插图未收录；正文不受影响。删除该书后重新下载可再试。"
                          % archive_chapters)
        shorts.append("%d 章插图包无法下载" % archive_chapters)
    fetch_failures = report.get("annotation_fetch_failures") or {}
    if any(fetch_failures.values()):
        count = int(report.get("chapters_with_annotation_fetch_failures") or 0)
        impact = "想法可能不完整或全部缺失" if report.get("thoughts_requested") else "划线数据可能不完整"
        paragraphs.append("%d 章的标注请求失败（划线请求 %d 次、想法批次 %d 次）；%s，不能视为没有标注。可稍后重试。"
                          % (count, fetch_failures.get("underlines", 0), fetch_failures.get("reviews", 0), impact))
        shorts.append("%d 章标注获取失败（%s）" % (count, impact))
    dropped = int(report.get("underline_ranges_dropped") or 0)
    if dropped:
        # The worker emits chapters_with_unplaced_underlines and keeps
        # chapters_with_dropped_underlines only for older builds. Read the new
        # name first and fall back, so the window agrees with the log instead of
        # reporting the underlines as missing from 0 chapters.
        unplaced = int(
            report.get("chapters_with_unplaced_underlines")
            or report.get("chapters_with_dropped_underlines") or 0)
        paragraphs.append("%d 条划线在原文里没有可用的位置标记，为避免标错句子已略去"
                          "（涉及 %d 章）。" % (dropped, unplaced))
        shorts.append("%d 条划线无法定位（%d 章）" % (dropped, unplaced))
    if not paragraphs:
        return ""
    if compact:
        # One line, no embedded newlines, so the status label cannot grow the
        # packed column and push the buttons out of the window.
        return "书已下载成功（正文完整）：%s。成品见「打开下载目录」。" % "；".join(shorts)
    break_line = chr(10)
    return ("书已下载成功，EPUB 可直接阅读。" + break_line * 2
            + break_line.join(paragraphs)
            + break_line * 2
            + "正文没有受影响。成品位置：点下方「打开下载目录」。")


# 运行记录面板：把 worker 的技术行翻成大白话（issue #99）。
# 规则按前缀/关键字匹配，命不中的行不通上屏——技术细节只留在日志文件里。
# 顺序重要：先判更具体的行（如 THROTTLED 失败），再判通用前缀。
_RUN_LOG_RULES = (
    ("AUTH_OK", lambda v: "登录状态正常，可以搜索书籍。"),
    ("SHELF\t", lambda v: "已读取微信书架。"),
    ("[RESUME]", lambda v: "已找到本地进度：" + v[len("[RESUME]"):].strip()),
    ("[SPAWN]", lambda v: "正在启动下载组件…"),
    ("[SERVICE]", lambda v: None),          # 耗时统计，纯技术
    ("[CSS]", lambda v: None),
    ("[ACL]", lambda v: None),
    ("[THROTTLED]", lambda v: "微信读书的访问频率限制还没解除，部分章节没取到；断点已保留，稍后点“继续下载”即可。"),
    ("[THROTTLE]", lambda v: "微信读书触发了访问频率限制，程序已自动降速并退避重试。"),
    ("[RETRY]", lambda v: ("微信读书触发了访问频率限制，程序正在自动降速并退避重试。"
                           if any(t in v for t in ("426", "429", "Too Many Requests", "rate limit"))
                           else "某个章节读取失败，程序正在自动重试；已完成的章节不受影响。")),
    ("[IMAGE]", lambda v: "有插图在微信读书上已不存在，已略去，正文没受影响。"),
    ("[ANNOTATION]", lambda v: "部分划线未能嵌入正文，已保留原文。"),
    ("[UNRESOLVED]", lambda v: "有一章的正文或划线无法安全确认，已记录并继续检查其它章节。"),
    ("[INCOMPLETE]", lambda v: "扫描完成，但仍有章节需要处理，没有生成不完整的 EPUB。"),
    ("[APPENDIX]", lambda v: "附录生成中…"),
    ("[CHECKPOINT]", lambda v: "本地进度已更新。"),
    ("PROBE_OK;", lambda v: "首章检查通过，可以开始下载。"),
    ("DONE ", lambda v: "下载完成，成品已放到导出目录。"),
    ("FAILED ", lambda v: "本次操作未完成：" + friendly_error(v)),
    ("OMISSIONS ", lambda v: "下载完成，成品已放到导出目录；缺失说明见完成提示。"),
    ("EPUB ", lambda v: None),
)


def _plain_run_line(value: str) -> str:
    """技术行 → 用户看得懂的一句话；不该上屏的行返回空串。

    先做结构化进度行 `[n/total] ...`，再按规则表匹配前缀。所有内容都先按
    「不泄露」处理：文案由规则生成，不把原始接口返回直接展示。
    """
    if not isinstance(value, str) or not value.strip():
        return ""
    # 章节进度：[12/155] ... 由引擎逐章打印
    match = re.match(r"^\[(\d+)/(\d+)\]", value)
    if match:
        return "正在下载第 %s/%s 章，本地断点会自动复用。" % match.groups()
    for prefix, render in _RUN_LOG_RULES:
        if value.startswith(prefix):
            text = render(value)
            return text.strip() if isinstance(text, str) else ""
    return ""


def _tidy_reason(reason) -> str:
    """A short failure reason for a dialog line.

    The stored status already reads like a sentence ("本次操作未完成：操作没有完成。
    已有进度已保留…"); wrapping it in （…） produced a doubled phrase and a doubled
    bracket in the queue summary.
    """
    text = str(reason or "").strip()
    for prefix in ("本次操作未完成：", "操作没有完成。"):
        if text.startswith(prefix):
            text = text[len(prefix):]
    return text.rstrip("。") or "未完成"


class _Scroller(ctk.CTkFrame):
    """A clipped viewport whose content is moved as one canvas window item.

    Two earlier attempts failed, for different reasons:

    * CTkScrollableFrame scrolls with Canvas.yview: Tk BitBlts the canvas and
      moves the window item afterwards, so fast drags show text in its old
      place for a few frames.
    * A plain Frame with place() has no BitBlt, but Tk frames do not clip child
      windows, so rows scrolled out of the area were still painted outside it.

    Here a tk.Canvas provides the clip (it clips window items by definition)
    and scrolling moves that item with coords(), never yview(): the canvas
    itself does not scroll, so there is no background blit, and the item is
    moved in one operation with every widget inside it.

    `content` is the frame callers add rows to.
    """

    @staticmethod
    def _solid_bg(widget):
        while widget is not None:
            try:
                color = widget.cget("fg_color")
            except Exception:
                color = None
            if isinstance(color, str) and color not in ("", "transparent"):
                return color
            widget = getattr(widget, "master", None)
        return "#FFFFFF"

    def __init__(self, parent, scrollbar_button_color=None,
                 scrollbar_button_hover_color=None, **kwargs):
        kwargs.setdefault("fg_color", "transparent")
        kwargs.pop("corner_radius", None)
        super().__init__(parent, corner_radius=0, **kwargs)
        fg = kwargs.get("fg_color", "transparent")
        clip_bg = fg if isinstance(fg, str) and fg not in ("", "transparent")             else self._solid_bg(parent)
        self._clip = tk.Canvas(self, highlightthickness=0, bd=0, bg=clip_bg)
        self._clip.pack(side="left", fill="both", expand=True)
        bar_kwargs = {"orientation": "vertical", "width": 12,
                      "command": self._on_scroll, "fg_color": "transparent"}
        if scrollbar_button_color is not None:
            bar_kwargs["button_color"] = scrollbar_button_color
        if scrollbar_button_hover_color is not None:
            bar_kwargs["button_hover_color"] = scrollbar_button_hover_color
        self._bar = ctk.CTkScrollbar(self, **bar_kwargs)
        self._bar.pack(side="right", fill="y", padx=(2, 0))
        self.content = ctk.CTkFrame(self._clip, fg_color=kwargs.get("fg_color", "transparent"),
                                    corner_radius=0)
        self._item = self._clip.create_window(0, 0, window=self.content, anchor="nw")
        self._offset = 0
        self.content.bind("<Configure>", lambda _e: self._refresh())
        self._clip.bind("<Configure>", lambda _e: self._refresh())
        # CTk widgets override bind_all() to raise; go through tkinter itself.
        tk.Misc.bind_all(self, "<MouseWheel>", self._on_wheel, add="+")

    def _metrics(self):
        total = max(1, self.content.winfo_reqheight())
        view = max(1, self._clip.winfo_height())
        return total, view

    def _refresh(self):
        total, view = self._metrics()
        max_offset = max(0, total - view)
        self._offset = max(0, min(int(self._offset), max_offset))
        try:
            width = max(1, self._clip.winfo_width())
            self._clip.itemconfigure(self._item, width=width)
            self._clip.coords(self._item, 0, -self._offset)
            # coords() 只挪窗口项，canvas 不一定会重画它离开的区域；快速拖动时
            # 旧位置会一层层叠成"多张卡片"。把空闲任务跑完，让 canvas 立刻重画。
            self._clip.update_idletasks()
            first = self._offset / total
            last = min(1.0, (self._offset + view) / total)
            self._bar.set(first, last)
        except Exception:
            pass

    def _on_scroll(self, *args):
        total, view = self._metrics()
        if not args:
            return
        if args[0] == "moveto":
            self._offset = int(float(args[1]) * total)
        elif args[0] == "scroll":
            amount = int(args[1])
            step = view if len(args) > 2 and args[2] == "pages" else 24
            self._offset += amount * step
        self._refresh()

    def _on_wheel(self, event):
        try:
            x, y = self.winfo_pointerxy()
            inside = (self.winfo_rootx() <= x <= self.winfo_rootx() + self.winfo_width()
                      and self.winfo_rooty() <= y <= self.winfo_rooty() + self.winfo_height())
        except Exception:
            return
        if not inside:
            return
        self._offset -= int(event.delta / 120) * 60
        self._refresh()
        return "break"


class _CanvasText:
    """cget/configure shim over one canvas text item (tests read these)."""

    def __init__(self, owner, item):
        self._owner = owner
        self._item = item

    def cget(self, key):
        if key == "text":
            return self._owner.canvas.itemcget(self._item, "text")
        if key == "image":
            return self._owner.cover_image(self._owner._bid_of(self._item))
        return ""

    def configure(self, **kwargs):
        if "text" in kwargs:
            self._owner.canvas.itemconfigure(self._item, text=kwargs["text"])

    def winfo_exists(self):
        return True


class _ResultRowView:
    """What the old `content.winfo_children()` loop used to see."""

    def __init__(self):
        pass

    def destroy(self):
        pass


class _ResultContentView:
    def __init__(self, owner):
        self._owner = owner

    def winfo_children(self):
        return [_ResultRowView() for _ in self._owner.rows]


class _ResultCanvas(ctk.CTkFrame):
    """Search results drawn straight onto a canvas.

    Every earlier attempt kept the cards as child windows, and Tk's canvas
    scrolls child windows in two steps (blit the background, move the windows
    afterwards); a fast dragbar drag showed the two out of step no matter how
    the move was issued. Canvas *items* are part of the canvas bitmap, so they
    scroll as one image and cannot tear. Rows are therefore drawn as items:
    background, accent bar, cover, four text lines, checkbox.
    """

    ROW_HEIGHT = 150  # 基准逻辑像素；显示时乘缩放系数（见 _scale / _row_h）

    def __init__(self, parent, app):
        super().__init__(parent, fg_color=app.CARD, corner_radius=0)
        self.app = app
        self.canvas = tk.Canvas(self, takefocus=True, highlightthickness=1,
                                highlightcolor=app.ACCENT, highlightbackground=app.CARD, bd=0, bg=app.CARD)
        self.canvas.pack(side="left", fill="both", expand=True)
        self._bar = ctk.CTkScrollbar(
            self, orientation="vertical", width=12, command=self.canvas.yview,
            fg_color="transparent", button_color=app.HAIRLINE,
            button_hover_color=app.ACCENT_TINT)
        self._bar.pack(side="right", fill="y", padx=(2, 0))
        self.canvas.configure(yscrollcommand=self._bar.set)
        self.rows: list[dict] = []
        self.items: dict[str, dict] = {}
        # _covers 存解码原图（PIL），_photo_refs 存按槽位裁出的 PhotoImage：
        # 缩放系数变了重绘能按新槽位重新裁，高 DPI 不拿旧尺寸小图硬凑（issue #94）。
        self._covers: dict[str, object] = {}
        self._photo_refs: dict[str, object] = {}
        self._bid_by_item: dict[int, str] = {}
        self._focus_index = 0
        self.canvas.bind("<Configure>", lambda _e: self.redraw())
        self.canvas.bind("<Button-1>", self._on_click)
        self.canvas.bind("<MouseWheel>", self._on_wheel)
        # 改系统 DPI / 跨屏拖动不会触发 <Configure>：tk.Canvas 不在 CTk 缩放轮询的
        # 通知名单里，自己登记回调，系数一变就重画（issue #94）。
        self._font_cache: dict = {}
        self._scale_value = _widget_scale(self.canvas)
        try:
            ctk.ScalingTracker.add_widget(self._on_scaling_changed, self)
        except Exception:
            pass
        for key in ("Up", "Down", "Home", "End", "space", "Return"):
            self.canvas.bind("<" + key + ">", self._on_key)

    # -- compatibility with the widget-based code/tests -------------------
    @property
    def content(self):
        return _ResultContentView(self)

    def _bid_of(self, item):
        return self._bid_by_item.get(item, "")

    def cover_image(self, bid):
        return self._covers.get(bid)

    def row_count(self):
        return len(self.rows)

    # -- scaling（issue #94） ---------------------------------------------
    def destroy(self):
        try:
            ctk.ScalingTracker.remove_widget(self._on_scaling_changed, self)
        except Exception:
            pass
        super().destroy()

    def _on_scaling_changed(self, _widget_scaling, _window_scaling):
        self.redraw()

    def _scale(self) -> float:
        """取当前缩放倍率并缓存；redraw 每次先刷新，绘图与命中计算共用缓存值。"""
        self._scale_value = _widget_scale(self.canvas)
        return self._scale_value

    def _row_h(self) -> int:
        return max(1, int(round(self.ROW_HEIGHT * self._scale_value)))

    def _scaled_font(self, size, weight="normal"):
        """画布文字的字体：CTkFont 不随缩放走，转成缩放后的 Tk 字体元组。

        create_scaled_tuple 是 CTk 控件自己绘制时走的同一条路
        （scaling_base_class._apply_font_scaling）；按 (字号, 粗细, 缩放) 缓存，
        重绘不反复造字体对象。
        """
        key = (size, weight, round(self._scale_value, 3))
        cached = self._font_cache.get(key)
        if cached is None:
            cached = _font(size, weight).create_scaled_tuple(self._scale_value)
            self._font_cache[key] = cached
        return cached

    def _cover_slot(self):
        """封面槽位的缩放后尺寸；画槽位矩形与裁封面共用，两边不得漂移。"""
        s = self._scale_value
        return (max(1, int(round((self.app.COVER_W // 2) * s))),
                max(1, int(round((self.app.COVER_H // 2) * s))))

    # -- drawing ---------------------------------------------------------
    def rows_changed(self, rows):
        self.rows = list(rows)
        self._focus_index = next((i for i, row in enumerate(self.rows)
                                  if str(row.get("bookId")) == self.app.selected_id), 0)
        self.redraw()

    def redraw(self):
        canvas = self.canvas
        self._scale()
        top = canvas.yview()[0] if self.rows else 0.0
        canvas.delete("all")
        self.items.clear()
        self._bid_by_item.clear()
        width = max(canvas.winfo_width(), 200)
        for index, row in enumerate(self.rows):
            self._draw_row(index, row, width)
        canvas.configure(scrollregion=(0, 0, width, len(self.rows) * self._row_h()))
        if self.rows:
            canvas.yview_moveto(top)

    def _draw_row(self, index, row, width):
        app = self.app
        canvas = self.canvas
        s = self._scale_value

        def px(value):
            return int(round(value * s))

        bid = str(row.get("bookId") or "")
        tag = "row:%s" % bid
        check_tag = "check:%s" % bid
        h = self._row_h()
        y = index * h
        selected = bid == app.selected_id
        bg = canvas.create_rectangle(0, y, width, y + h, outline="",
                                     fill=app.GREEN_TINT if selected else app.CARD,
                                     tags=(tag,))
        bar = canvas.create_rectangle(0, y, px(3), y + h, outline="",
                                      fill=app.ACCENT if selected else app.CARD,
                                      tags=(tag,))
        cover_w, cover_h = self._cover_slot()
        cover_x, cover_y = px(12), y + px(14)
        cover_bg = canvas.create_rectangle(cover_x, cover_y, cover_x + cover_w,
                                           cover_y + cover_h, fill=app.SUNKEN,
                                           outline="", tags=(tag,))
        cover_text = canvas.create_text(cover_x + cover_w // 2, cover_y + cover_h // 2,
                                        text="暂无封面" if bid in self._covers else "封面",
                                        fill=app.FAINT, font=self._scaled_font(10), tags=(tag,))
        text_x = cover_x + cover_w + px(14)
        wrap = max(px(120), width - text_x - px(16))
        title = canvas.create_text(text_x, y + px(10), text=str(row.get("title") or "未命名书籍"),
                                   anchor="nw", width=wrap, font=self._scaled_font(13, "bold"),
                                   fill=app.INK, tags=(tag,))
        author = canvas.create_text(text_x, y + px(44), text=str(row.get("author") or "作者未知"),
                                    anchor="nw", font=self._scaled_font(11), fill=app.MUTED, tags=(tag,))
        category = str(row.get("category") or "").strip()
        if not category:
            category = "暂无信息" if app.search_done else "分类加载中…"
        cat = canvas.create_text(text_x, y + px(66), text="分类：%s" % category, anchor="nw",
                                 font=self._scaled_font(11), fill=app.FAINT, tags=(tag,))
        raw_rating = row.get("newRating")
        try:
            rated = raw_rating not in (None, "") and float(raw_rating) > 0
        except (TypeError, ValueError):
            rated = False
        rating = canvas.create_text(text_x, y + px(90),
                                    text=card_rating_text(raw_rating, row.get("newRatingCount")),
                                    anchor="nw", font=self._scaled_font(11),
                                    fill=app.AMBER if rated else app.FAINT, tags=(tag,))
        check_var = app._card_checks.get(bid)
        checked = bool(check_var.get()) if check_var is not None else False
        box_size = px(16)
        box_x, box_y = text_x, y + px(116)
        box = canvas.create_rectangle(box_x, box_y, box_x + box_size, box_y + box_size,
                                      width=2, outline=app.ACCENT if checked else app.MUTED,
                                      fill=app.ACCENT if checked else app.CARD,
                                      tags=(tag, check_tag))
        if checked:
            canvas.create_line(box_x + px(3), box_y + px(8), box_x + px(7), box_y + px(12),
                               box_x + px(13), box_y + px(4), fill="#FFFFFF", width=2,
                               tags=(tag, check_tag))
        canvas.create_text(box_x + px(24), box_y + px(8), text="加入队列", anchor="w",
                           fill=app.MUTED, font=self._scaled_font(10), tags=(tag, check_tag))
        canvas.create_line(0, y + h - 1, width, y + h - 1, fill=app.HAIRLINE,
                           tags=(tag,))
        self.items[bid] = {"bg": bg, "bar": bar, "cover_bg": cover_bg,
                           "cover_text": cover_text, "category": cat, "title": title,
                           "rating": rating, "check": box}
        for item in (bg, bar, cover_bg, cover_text, title, author, cat, rating, box):
            self._bid_by_item[item] = bid
        if bid in self._covers:
            self.set_cover(bid, self._covers[bid])

    # -- interactions ----------------------------------------------------
    def _row_at(self, event):
        return int(self.canvas.canvasy(event.y) // self._row_h())

    def _on_click(self, event):
        x = self.canvas.canvasx(event.x)
        y = self.canvas.canvasy(event.y)
        s = self._scale_value
        index = int(y // self._row_h())
        if not (0 <= index < len(self.rows)):
            return
        self.canvas.focus_set()
        self._focus_index = index
        row = self.rows[index]
        bid = str(row.get("bookId") or "")
        entry = self.items.get(bid) or {}
        box = entry.get("check")
        if box is not None:
            x0, y0, x1, y1 = self.canvas.coords(box)
            if (x0 - int(round(4 * s)) <= x <= x0 + int(round(80 * s))
                    and y0 - int(round(6 * s)) <= y <= y1 + int(round(6 * s))):
                self._toggle_check(bid)
                return
        self.app._select_book(dict(row))

    def _toggle_check(self, bid):
        var = self.app._card_checks.get(bid)
        if var is None:
            var = tk.BooleanVar(value=False)
            self.app._card_checks[bid] = var
        var.set(not var.get())
        self.refresh_check(bid)
        self.app._on_card_check(bid)

    def _on_key(self, event):
        if not self.rows:
            return "break"
        index = min(self._focus_index, len(self.rows) - 1)
        if event.keysym in ("Up", "Down"):
            index = max(0, min(index + (1 if event.keysym == "Down" else -1), len(self.rows) - 1))
        elif event.keysym in ("Home", "End"):
            index = 0 if event.keysym == "Home" else len(self.rows) - 1
        self._focus_index = index
        row = self.rows[index]
        self.app._select_book(dict(row))
        if event.keysym == "space":
            self._toggle_check(str(row.get("bookId") or ""))
        top = self.canvas.canvasy(0)
        row_h = self._row_h()
        if index * row_h < top or (index + 1) * row_h > top + self.canvas.winfo_height():
            self.canvas.yview_moveto(index / len(self.rows))
        return "break"

    def _on_wheel(self, event):
        self.canvas.yview_scroll(int(-event.delta / 120), "units")

    # -- updates ---------------------------------------------------------
    def set_selected(self, book_id):
        for bid, entry in self.items.items():
            chosen = bid == book_id
            self.canvas.itemconfigure(entry["bg"],
                                      fill=self.app.GREEN_TINT if chosen else self.app.CARD)
            self.canvas.itemconfigure(entry["bar"],
                                      fill=self.app.ACCENT if chosen else self.app.CARD)

    def set_category(self, book_id, text):
        entry = self.items.get(book_id)
        if entry is not None:
            self.canvas.itemconfigure(entry["category"], text=text)

    def set_cover(self, book_id, image):
        """缓存解码原图，并按当前缩放槽位裁出照片画上（issue #94）。

        存原图而不是成品照片：缩放系数变了（跨屏、改系统 DPI）重绘时能按新槽位
        重新裁，不会拿旧尺寸的小图硬凑。thumbnail 只缩不放，宽高比不破坏。
        """
        entry = self.items.get(book_id)
        self._covers[book_id] = image
        previous = entry.pop("cover_image", None) if entry is not None else None
        if previous is not None:
            self.canvas.delete(previous)
            self._bid_by_item.pop(previous, None)
        if entry is None:
            return
        if image is None:
            self.canvas.itemconfigure(entry["cover_text"], text="暂无封面")
            return
        x0, y0, _x1, _y1 = self.canvas.coords(entry["cover_bg"])
        scaled = image.copy()
        scaled.thumbnail(self._cover_slot(), Image.LANCZOS)
        # master 必须显式绑当前画布：ImageTk 默认关联"第一个创建的 Tk root"，
        # 全量测试里前面的 root 销毁后，新 PhotoImage 会挂到死 root 上，报
        # "image pyimageNNN doesn't exist"（issue #94 实测）。
        photo = ImageTk.PhotoImage(scaled, master=self.canvas)
        self._photo_refs[book_id] = photo
        item = self.canvas.create_image(x0, y0, anchor="nw", image=photo,
                                        tags=("row:%s" % book_id,))
        entry["cover_image"] = item
        self._bid_by_item[item] = book_id
        self.canvas.itemconfigure(entry["cover_text"], text="")

    def refresh_check(self, book_id):
        entry = self.items.get(book_id)
        if entry is None:
            return
        s = self._scale_value

        def px(value):
            return int(round(value * s))

        check_var = self.app._card_checks.get(book_id)
        checked = bool(check_var.get()) if check_var is not None else False
        x0, y0, x1, y1 = self.canvas.coords(entry["check"])
        self.canvas.itemconfigure(entry["check"],
                                  fill=self.app.ACCENT if checked else self.app.CARD,
                                  outline=self.app.ACCENT if checked else self.app.MUTED)
        for item in self.canvas.find_withtag("check:%s" % book_id):
            if self.canvas.type(item) == "line":
                self.canvas.delete(item)
        if checked:
            self.canvas.create_line(x0 + px(3), y0 + px(8), x0 + px(7), y0 + px(12),
                                    x0 + px(13), y0 + px(4),
                                    fill="#FFFFFF", width=2,
                                    tags=("row:%s" % book_id, "check:%s" % book_id))


class _ShelfCanvas(ctk.CTkFrame):
    """WeRead shelf drawn as canvas items (same reason as _ResultCanvas)."""

    ROW_HEIGHT = 62  # 基准逻辑像素；显示时乘缩放系数（见 _scale / _row_h）
    COVER_W, COVER_H = 36, 46
    DECODE_H = 48  # 解码框略高于槽位，给横竖比不合适的封面留余量

    def __init__(self, parent, app):
        super().__init__(parent, fg_color=app.SUNKEN, corner_radius=8)
        self.app = app
        self.canvas = tk.Canvas(self, highlightthickness=0, bd=0, bg=app.SUNKEN)
        self.canvas.pack(side="left", fill="both", expand=True, padx=(4, 0), pady=4)
        self._bar = ctk.CTkScrollbar(
            self, orientation="vertical", width=12, command=self.canvas.yview,
            fg_color="transparent", button_color=app.HAIRLINE,
            button_hover_color=app.ACCENT_TINT)
        self._bar.pack(side="right", fill="y", padx=(2, 4), pady=4)
        self.canvas.configure(yscrollcommand=self._bar.set)
        self.rows: list[dict] = []
        self.items: dict[str, dict] = {}
        # 与 _ResultCanvas 同一套（issue #94）：存解码原图，按缩放槽位裁照片。
        self._covers: dict[str, object] = {}
        self._photo_refs: dict[str, object] = {}
        self._empty = ""
        self.canvas.bind("<Configure>", lambda _e: self.redraw())
        self.canvas.bind("<Button-1>", self._on_click)
        self.canvas.bind("<MouseWheel>", self._on_wheel)
        self._font_cache: dict = {}
        self._scale_value = _widget_scale(self.canvas)
        try:
            ctk.ScalingTracker.add_widget(self._on_scaling_changed, self)
        except Exception:
            pass

    def destroy(self):
        try:
            ctk.ScalingTracker.remove_widget(self._on_scaling_changed, self)
        except Exception:
            pass
        super().destroy()

    def _on_scaling_changed(self, _widget_scaling, _window_scaling):
        self.redraw()

    def _scale(self) -> float:
        self._scale_value = _widget_scale(self.canvas)
        return self._scale_value

    def _row_h(self) -> int:
        return max(1, int(round(self.ROW_HEIGHT * self._scale_value)))

    def _scaled_font(self, size, weight="normal"):
        """与 _ResultCanvas._scaled_font 同一条路；注释见那边。"""
        key = (size, weight, round(self._scale_value, 3))
        cached = self._font_cache.get(key)
        if cached is None:
            cached = _font(size, weight).create_scaled_tuple(self._scale_value)
            self._font_cache[key] = cached
        return cached

    def _cover_slot(self):
        s = self._scale_value
        return (max(1, int(round(self.COVER_W * s))),
                max(1, int(round(self.COVER_H * s))))

    def cover_decode_box(self):
        """封面解码框：跟随缩放，槽位画多大图就解多大，高 DPI 不发虚。"""
        s = self._scale_value
        return (max(1, int(round(self.COVER_W * s))),
                max(1, int(round(self.DECODE_H * s))))

    @property
    def content(self):
        return _ResultContentView(self)

    def row_count(self):
        return len(self.rows)

    def rows_changed(self, rows):
        self.rows = list(rows)
        self._empty = ""
        self.redraw()

    def show_empty(self, text):
        self.rows = []
        self._empty = text
        self.redraw()

    def redraw(self):
        canvas = self.canvas
        s = self._scale()

        def px(value):
            return int(round(value * s))

        top = canvas.yview()[0] if self.rows else 0.0
        canvas.delete("all")
        self.items.clear()
        width = max(canvas.winfo_width(), 200)
        if not self.rows:
            canvas.create_text(width // 2, max(px(60), canvas.winfo_height() // 2),
                               text=self._empty, fill=self.app.FAINT,
                               font=self._scaled_font(12), justify="center",
                               width=max(px(200), width - px(40)))
            canvas.configure(scrollregion=(0, 0, width, max(1, canvas.winfo_height())))
            return
        for index, book in enumerate(self.rows):
            self._draw_row(index, book, width)
        total = len(self.rows) * self._row_h()
        canvas.configure(scrollregion=(0, 0, width, total))
        canvas.yview_moveto(top)

    def _draw_row(self, index, book, width):
        app = self.app
        canvas = self.canvas
        s = self._scale_value

        def px(value):
            return int(round(value * s))

        bid = str(book.get("bookId") or "")
        tag = "shelf:%s" % bid
        h = self._row_h()
        y = index * h
        x0, y0 = px(4), y + px(3)
        x1, y1 = width - px(6), y + h - px(3)
        canvas.create_rectangle(x0, y0, x1, y1, fill=app.CARD, outline=app.HAIRLINE,
                                tags=(tag,))
        cw, ch = self._cover_slot()
        cover_x, cover_y = x0 + px(10), y0 + px(5)
        cover_bg = canvas.create_rectangle(cover_x, cover_y, cover_x + cw, cover_y + ch,
                                           fill=app.SUNKEN, outline="", tags=(tag,))
        cover_text = canvas.create_text(cover_x + cw // 2, cover_y + ch // 2, text="",
                                        fill=app.FAINT, font=self._scaled_font(9), tags=(tag,))
        text_x = cover_x + cw + px(10)
        button_w = px(64)
        wrap = max(px(80), x1 - button_w - px(24) - text_x)
        title = canvas.create_text(text_x, y0 + px(10), text=str(book.get("title") or "未命名书籍"),
                                   anchor="nw", width=wrap, font=self._scaled_font(13, "bold"),
                                   fill=app.INK, tags=(tag,))
        author = str(book.get("author") or "").strip() or "作者未知"
        category = str(book.get("category") or "").strip()
        meta = author + (" · " + category if category else "")
        meta_item = canvas.create_text(text_x, y0 + px(32), text=meta, anchor="nw", width=wrap,
                                       font=self._scaled_font(11), fill=app.FAINT, tags=(tag,))
        bx1 = x1 - px(12)
        bx0 = bx1 - button_w
        by0, by1 = y0 + px(13), y0 + px(43)
        canvas.create_rectangle(bx0, by0, bx1, by1, fill=app.ACCENT, outline="",
                                tags=(tag, "dl:%s" % bid))
        canvas.create_text((bx0 + bx1) // 2, (by0 + by1) // 2, text="下载", fill="#FFFFFF",
                           font=self._scaled_font(12), tags=(tag, "dl:%s" % bid))
        self.items[bid] = {"cover_bg": cover_bg, "cover_text": cover_text,
                           "title": title, "meta": meta_item, "button": (bx0, by0, bx1, by1),
                           "button_ids": [i for i in canvas.find_withtag("dl:%s" % bid)]}
        # 重绘（resize/maximize）会删掉所有 canvas item；已缓存封面必须在这里补回，
        # 否则书架页一拖窗口封面就全没了（搜索结果列表已在 #68 修过同样的坑）。
        if bid in self._covers:
            self.set_cover(bid, self._covers[bid])

    def _on_click(self, event):
        y = self.canvas.canvasy(event.y)
        index = int(y // self._row_h())
        if not (0 <= index < len(self.rows)):
            return
        book = self.rows[index]
        bid = str(book.get("bookId") or "")
        title = str(book.get("title") or "")
        if bid:
            self.app._download_from_shelf(bid, title)

    def _on_wheel(self, event):
        self.canvas.yview_scroll(int(-event.delta / 120), "units")

    def set_cover(self, book_id, image):
        """存解码原图并按当前缩放槽位裁照片；注释见 _ResultCanvas.set_cover。"""
        entry = self.items.get(book_id)
        self._covers[book_id] = image
        previous = entry.pop("cover_image", None) if entry is not None else None
        if previous is not None:
            self.canvas.delete(previous)
        if entry is None:
            return
        if image is None:
            self.canvas.itemconfigure(entry["cover_text"], text="暂无封面")
            return
        x0, y0, _x1, _y1 = self.canvas.coords(entry["cover_bg"])
        scaled = image.copy()
        scaled.thumbnail(self._cover_slot(), Image.LANCZOS)
        # master 必须显式绑当前画布：ImageTk 默认关联"第一个创建的 Tk root"，
        # 全量测试里前面的 root 销毁后，新 PhotoImage 会挂到死 root 上，报
        # "image pyimageNNN doesn't exist"（issue #94 实测）。
        photo = ImageTk.PhotoImage(scaled, master=self.canvas)
        self._photo_refs[book_id] = photo
        entry["cover_image"] = self.canvas.create_image(
            x0, y0, anchor="nw", image=photo, tags=("shelf:%s" % book_id,))
        self.canvas.itemconfigure(entry["cover_text"], text="")


class _LogWriter:
    """技术日志的后台写盘线程。

    为什么存在：`_persist_log` 在 Tk 线程里逐行 open/write，实测有一次被磁盘/杀软
    卡住 18 秒（desktop-general.log 的 [STALL_STACK]：_persist_log ← _poll），
    期间整个界面无响应。现在 `_persist_log` 只做入队（微秒级），这条守护线程负责
    落盘；批量化之后每批一次 open/write，磁盘压力也小得多。

    LOG_DIR 在**写盘时**才读模块全局：测试会重定向它，重定向之后的行必须进新目录。
    flush() 供测试与 shutdown 使用——sentinel 入队，处理完队列里所有既有行后置位。
    """

    def __init__(self) -> None:
        self._queue: "queue.Queue[tuple]" = queue.Queue()
        self._thread: threading.Thread | None = None
        self._start_lock = threading.Lock()

    def write(self, book_id: str, text: str) -> None:
        self._ensure()
        self._queue.put((book_id or "general", text))

    def flush(self, timeout: float = 30.0) -> None:
        """等队列里**已入队**的行全部落盘。不会终止线程。

        写线程可能正卡在上一批的长写盘上（CI 磁盘慢时实测 >5 秒），单个哨兵
        等不到就返回会让调用方读到旧文件——所以循环发哨兵直到截止时间。"""
        self._ensure()
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            done = threading.Event()
            self._queue.put((None, done))
            if done.wait(timeout=min(1.0, deadline - time.monotonic()) or 0.01):
                return

    def _ensure(self) -> None:
        if self._thread is not None and self._thread.is_alive():
            return
        with self._start_lock:
            if self._thread is None or not self._thread.is_alive():
                self._thread = threading.Thread(
                    target=self._run, daemon=True, name="weread-log-writer")
                self._thread.start()

    def _run(self) -> None:
        while True:
            batch = [self._queue.get()]
            while True:
                try:
                    batch.append(self._queue.get_nowait())
                except queue.Empty:
                    break
            files: dict[str, list[str]] = {}
            done_events = []
            for book_id, payload in batch:
                if book_id is None:
                    # flush sentinel：事件必须等这批**写盘完成**后再置位，
                    # 否则 flush() 返回时文件还没落地（实测竞态）。
                    if payload is not None:
                        done_events.append(payload)
                    continue
                files.setdefault(book_id, []).append(payload)
            try:
                for book_id, lines in files.items():
                    self._write_file(book_id, lines)
            except Exception:
                # 写线程绝不能死：线程一死，队列里的行（含 flush 哨兵）永远
                # 没人处理，所有等待方全部超时，日志从此静默丢失。
                pass
            for event in done_events:
                event.set()

    @staticmethod
    def _write_file(book_id: str, lines: list[str]) -> None:
        try:
            try:
                LOG_DIR.mkdir(parents=True, exist_ok=True)
            except OSError:
                pass
            with (LOG_DIR / ("desktop-%s.log" % book_id)).open(
                    "a", encoding="utf-8") as stream:
                stream.writelines(lines)
        except OSError:
            pass  # 与旧实现一致：日志写不进去不拖垮主流程


_LOG_WRITER = _LogWriter()


class DesktopApp:
    """Enterprise console layout: dark rail, white top bar, carded content.

    Everything the reference design defines is built for real: a dark sidebar
    with brand + nav + a green bar on the active item, a white top bar that
    carries the global search and account controls, a stat-card row, carded
    results/detail panels, and a full-width download card at the bottom.

    Surfaces stay as they were: cool grey ground, white cards, hairline rules,
    one muted green accent. SERIF is gone too -- the console voice is the OS
    UI sans at every size.
    """

    # surfaces
    BG = "#F0F2F5"           # cool grey page ground
    CARD = "#FFFFFF"         # primary surface
    SUNKEN = "#F7F8FA"       # nested surface: export panel, intro, inputs
    HAIRLINE = "#E3E6EA"     # 1px structural rule
    HAIRLINE_SOFT = "#EEF0F3"

    # ink
    INK = "#1F2937"          # primary text, near-black
    MUTED = "#4B5563"        # secondary
    FAINT = "#8B95A3"        # meta / tertiary

    # the one accent
    ACCENT = "#2D6A4F"
    ACCENT_HOVER = "#256048"
    ACCENT_TINT = "#EAF3EE"
    ACCENT_ON_TINT = "#256048"
    BLUE = ACCENT            # legacy alias; nothing should reference it now

    # semantic, all desaturated
    GREEN = "#2D6A4F"
    GREEN_TINT = "#EAF3EE"
    RED = "#C0392F"
    RED_TINT = "#FDEAEC"
    AMBER = "#B7791F"
    AMBER_TINT = "#FDF5E6"

    # the dark navigation rail (reference design's sidebar). CustomTkinter only
    # accepts hex colours, so the reference's rgba(255,255,255,.09) is flattened
    # onto the rail's own gradient here.
    SIDE_BG = "#1D2632"
    SIDE_BG_2 = "#232E3C"
    SIDE_TXT = "#AEB8C5"
    SIDE_TXT_HI = "#FFFFFF"
    SIDE_ACTIVE = "#2A3646"
    SIDE_HOVER = "#242F3D"

    RADIUS = 8
    COVER_W, COVER_H = 54, 76
    # Small on purpose: the selected card in the list already shows the cover,
    # and every pixel here goes to the introduction instead.
    DETAIL_COVER_W, DETAIL_COVER_H = 72, 88

    def __init__(self, root: ctk.CTk):
        self.root = root
        root.report_callback_exception = self._handle_callback_exception
        root.title(APP_TITLE)
        # The window's own icon, so the title bar and the taskbar button show the
        # same art as the file and the shortcut. Without iconphoto() Tk shows its
        # default widget icon no matter what the exe carries.
        self._set_window_icon(root)
        # 680 logical px = 850 physical, which fits a 1536x864 screen at 125%
        # scaling. The previous 790 was 988 physical px -- taller than the
        # display itself, so part of the window was always off-screen.
        root.geometry("1120x680")
        root.minsize(980, 580)
        # NOTE (2026-10-13): building while withdrawn (root.withdraw()) together
        # with a splash cover in main() was tried to stop the launch from
        # painting region by region. Both were reverted at the user's request.
        # Measurement is why: the ~1.4 s first paint is a FIXED CustomTkinter/Tk
        # cost -- 201 widgets painted in 876 ms and 1201 in 827 ms -- so no
        # layout change removes it, and hiding it costs a second window. The
        # visible build is the accepted trade.
        ctk.set_appearance_mode("light")
        ctk.set_default_color_theme("blue")
        self.events: queue.Queue[tuple] = queue.Queue()
        # 常驻 worker：只承担 auth/shelf/search/book-info/probe，导出与登录
        # 仍各自起进程。首次请求时启动（约 1 s），之后复用同一个 LuaJIT。
        self._service = _ServiceClient(self._persist_log)
        # 常驻请求没有 process 可用来判断"还在跑"，用 job 号记着；
        # 不记的话 _is_busy() 会立刻返回 False，用户可以叠第二个任务。
        self._service_job: int | None = None
        self.process: subprocess.Popen | None = None
        # True between "the user clicked" and "the off-thread Popen returned";
        # see _start_worker for why the spawn no longer runs on the Tk thread.
        self._spawn_pending = False
        self.reader: threading.Thread | None = None
        self.current_action = ""
        self.job_seq = 0
        self.last_failure = False
        self.last_unresolved = False
        # 界面偏好（issue #97 起）：目前只有「下载完成后定位成品」。
        self._prefs = load_ui_prefs()
        # 引擎最后一次报的成品路径（DONE 行），完成后用它定位文件。
        self._last_artifact = ""
        # 启动静默检查登录进行中：只更新角标，不改状态栏、不弹提示（issue #98）。
        self._silent_auth_pending = False
        # 运行记录面板的有界缓存（issue #99）：切页不丢，最多留 200 条。
        self._run_log: list[str] = []
        self._run_log_box = None
        # What the last finished book is missing. A degraded download is only
        # better than a failed one if the reader is told what went missing.
        self.omissions = None
        self.selected_id = ""
        self.selected_title = ""
        self.selected_author = ""
        # 队列正在下载的那本。下载中用户点另一本书浏览会把 selected_* 改成
        # 浏览的那本，所以暂停续队和结果标签都不能再读 selected_*。
        self._queue_book: dict | None = None
        self.book_info: dict = {}
        self.cover_image = None
        self.book_rows: dict[str, dict] = {}
        self.pending_book: dict | None = None
        self.info_loaded = False
        # Every CTkImage we hand to a label must stay referenced for the whole
        # session: CTkLabel._update_image() is a no-op for image=None, so the
        # inner Tk label keeps pointing at the previous image name. Once that
        # CTkImage is garbage collected Tk deletes the image and every later
        # text update dies with `TclError: image "pyimageN" doesn't exist`.
        self._image_refs: list = []
        self.card_widgets: dict[str, dict] = {}
        self.cover_cache: dict[str, bytes | None] = {}
        self.cover_slots = threading.Semaphore(4)
        # Search results are kept in full but only one page is ever built into
        # widgets, so the redraw cost per page stays bounded.
        self.result_rows: list[dict] = []
        self.page_index = 0
        # 排队下载（方案A）：勾选框 + 加入队列。bookId -> BooleanVar 记录勾选状态，
        # download_queue 按勾选/加入顺序维护待下载列表（per-book 锁互不冲突，串行即可）。
        self._card_checks: dict[str, tk.BooleanVar] = {}
        self.download_queue: list[dict] = []
        self.queue_running: bool = False
        # 队列暂停：_pause_requested 由「暂停下载」置位，_handle_done 看到它就不接
        # 下一本；queue_paused 表示队列真的停住了，按钮此时变「继续队列」。
        self.queue_paused: bool = False
        self._pause_requested: bool = False
        # 运行中取消勾选 = 跳过这本，而不是"它照样下载"。
        self._queue_skipped: set[str] = set()
        # 队列里每本的结果：(书名, 是否成功, 失败原因)。跑完一次性汇总，
        # 不然 5 本里 3 本失败，用户看到的仍是"全部完成"。
        self.queue_results: list[tuple[str, bool, str]] = []
        # 失败要留得住：FAILED 行把友好原因存这里，选书/搜索都不会把它冲掉，
        # 直到用户重试或开始新任务。原实现只写一行状态，下一条输出就覆盖了。
        self.last_failure_status: str | None = None
        # 「检查更新」在设置页按需创建；更新失败的回调可能先于那个页面存在，
        # 所以先占位，使用处必须判断 None。
        self.check_update_button = None
        # 搜索是否已经结束。卡片重绘时据此区分「还在加载」和「没拿到」：
        # 没有它，选中一本书触发的 _render_page() 会把已经降级的分类又变回
        # 「分类加载中…」，看起来像永远加载不出来。
        self.search_done: bool = False
        self.status = tk.StringVar(value="准备就绪。第一步：检查登录状态。")
        # Non-zero while a modal dialog owns the main loop, so the stall
        # watchdog can tell a waiting dialog from a wedged thread.
        self._modal_depth = 0
        self.login_dialog = None
        self.login_thread = None
        self.login_cancel = threading.Event()
        self.login_otp = ""
        self._pending_otp = ""
        self._log_buffer: list[str] = []
        # Set by the sampler thread when its own sleep comes back late, which is
        # how a machine suspend is told apart from a wedged Tk thread. Consumed
        # by the next tick so it is reported exactly once.
        self._resume_mark = 0.0
        self._build()
        self._restore_login_identity()
        # After the build, not before: building the window costs over a second,
        # and charging that to the first tick logged a 1.3 s [STALL] on every
        # single launch. The loop starts here.
        self._last_tick_end = time.perf_counter()
        # 头两次 tick 不计卡顿：_build() 只是创建控件，真正的布局/绘制发生在
        # 第一次 update() 里，慢机器上这一步能超过 1.2 s（实测 1.3 s）。把它
        # 记成"卡死"正是那个测试要防的噪声——标记天天响，真卡死就没人看了。
        self._poll_ticks = 0
        self._stall_stop = threading.Event()
        self._stall_watcher = threading.Thread(
            target=self._watch_for_stalls, name="stall-watch", daemon=True)
        self.root.bind("<Destroy>", self._stop_stall_watch, add="+")
        self._stall_watcher.start()
        self.root.after(100, self._poll)

    def _app_icon_path(self):
        """Locate weread-app.ico in both the source and the frozen layout."""
        candidates = []
        here = Path(__file__).resolve().parent
        if getattr(sys, "frozen", False):
            # PyInstaller onefile unpacks into _MEIPASS; onedir keeps the exe
            # directory. Check both, then the install tree next to it.
            mei = Path(getattr(sys, "_MEIPASS", "") or here)
            exe_dir = Path(sys.executable).resolve().parent
            for base in (mei, exe_dir, exe_dir.parent):
                candidates.append(base / "assets" / "weread-app.ico")
                candidates.append(base / "weread-app.ico")
        else:
            # This module lives in src/weread/, while assets/ sits under packaging/.
            candidates.append(here.parent.parent / "packaging" / "assets" / "weread-app.ico")
            candidates.append(here / "assets" / "weread-app.ico")
        return next((c for c in candidates if c.is_file()), None)

    def _app_icon_pil(self, size=32):
        """One frame of the app icon as a PIL RGBA image, cached per size.

        The .ico already carries 16..256px frames, so the real frame is pulled
        out rather than downscaling the 256px one into a blur at 16px.
        """
        cache = getattr(self, "_icon_pil_cache", None)
        if cache is None:
            cache = self._icon_pil_cache = {}
        if size in cache:
            return cache[size]
        path = self._app_icon_path()
        if path is None:
            return None
        try:
            from PIL import Image
            img = Image.open(path).convert("RGBA").resize(
                (size, size), Image.LANCZOS)
        except Exception:
            return None
        cache[size] = img
        return img

    def _app_icon_photo(self, size=32):
        """The same icon as a Tk PhotoImage, which is what iconphoto() takes.

        Tk's PhotoImage reads GIF/PPM/PGM but not raw RGBA bytes, so the frame is
        re-encoded as GIF on the way through.
        """
        cache = getattr(self, "_icon_photo_cache", None)
        if cache is None:
            cache = self._icon_photo_cache = {}
        if size in cache:
            return cache[size]
        img = self._app_icon_pil(size)
        if img is None:
            return None
        try:
            import tkinter as _tk
            buf = io.BytesIO()
            img.save(buf, format="GIF")
            buf.seek(0)
            photo = _tk.PhotoImage(data=buf.read())
        except Exception:
            return None
        cache[size] = photo
        return photo

    def _set_window_icon(self, root):
        """Give the window the app icon, in both source and frozen layouts.

        The exe's own icon is not enough: Tk draws its default widget icon in
        the title bar and the taskbar unless iconphoto() is called. So the .ico
        has to be found at run time as well.
        """
        if self._app_icon_path() is None:
            print("[ICON] weread-app.ico not found; using the Tk default",
                  file=sys.stderr)
            return
        frames = [self._app_icon_photo(s) for s in (48, 32, 24, 16)]
        frames = [f for f in frames if f is not None]
        if not frames:
            print("[ICON] could not read any icon frame", file=sys.stderr)
            return
        try:
            # Clear CustomTkinter's default icon first. On Windows a window's
            # iconbitmap (an HICON) outranks iconphoto, and CTk installs its own
            # blue placeholder -- so setting the photo alone silently did
            # nothing and the title bar kept showing CTk's icon. Verified by
            # isolating it: tk.Tk() honoured iconphoto, ctk.CTk() did not until
            # iconbitmap was cleared.
            try:
                root.iconbitmap("")
            except Exception:
                pass
            # keep them alive: a garbage-collected PhotoImage makes Tk raise
            # "image doesn't exist" on the next update
            self._icon_refs = frames
            root.iconphoto(True, *frames)
        except Exception as exc:
            # Never fatal: a missing icon must not stop the window from opening,
            # and this runs before the log writer's own state exists.
            print("[ICON] could not apply the window icon: %s: %s"
                  % (type(exc).__name__, exc), file=sys.stderr)

    def _restore_login_identity(self):
        """Show the already-saved account on the login button at startup."""
        stored = weread_login.load_saved_credentials()
        ready = bool(stored.get("api_key")) and bool(stored.get("cookies", {}).get("wr_skey"))
        if not ready:
            return
        self._set_login_identity((stored.get("account") or {}).get("name", ""))
        self._refresh_logout_button()

    def _set_login_identity(self, name=None):
        """Put the account name on the login button once we know who is signed in.

        name=None means signed out, name="" means signed in without a known
        display name (manual entry), otherwise it is the account's name.
        """
        if name is None:
            self.login_button.configure(text="登录 / 切换账号")
            return
        name = str(name).strip()
        if not name:
            self.login_button.configure(text="已登录")
            return
        if len(name) > 8:
            name = name[:8] + "…"
        self.login_button.configure(text=name)

    def _section(self, parent, numeral: str, title: str, padx: int = 0,
                 pady: int = 0, grid_at=None):
        """A numbered section heading closed by a hairline rule.

        The numeral is set in the accent so the three steps read as a sequence
        without needing boxes around each one. `grid_at` places the heading with
        grid() for containers whose other children are gridded -- Tk forbids
        mixing the two managers in one parent.

        `pady` is the breathing room above the heading; without it the title sat
        flush against the panel's top edge, which read as cramped.
        """
        head = ctk.CTkFrame(parent, fg_color="transparent")
        if grid_at is None:
            head.pack(fill="x", padx=padx, pady=(pady, 0))
        else:
            head.grid(**grid_at)
        row = ctk.CTkFrame(head, fg_color="transparent")
        row.pack(fill="x")
        ctk.CTkLabel(row, text=numeral, text_color=self.ACCENT,
                     font=_font(12, "bold")).pack(side="left", padx=(0, 8))
        ctk.CTkLabel(row, text=title, text_color=self.INK,
                     font=_font(15, "bold")).pack(side="left")
        ctk.CTkFrame(head, height=1, fg_color=self.HAIRLINE).pack(fill="x", pady=(8, 0))
        return head

    def _nav_item(self, parent, text: str, glyph: str, active: bool = False, command=None):
        """One sidebar entry in the reference design's dark rail.

        A single CTkButton with no child widgets. That is deliberate and it is
        the whole point of this method:

        MEASURED 2026-10-12 -- a CTkButton with a bar and two labels packed on
        top of it looked right and hovered correctly, but clicking did nothing:
        the children sit above the button's canvas, so clicks reached a label
        and the button's command never ran. Binding the children too ("+") did
        not fix it either, because CustomTkinter's bind() here does not report
        or reliably register on those child frames/labels.

        CTkButton's own command is wired by CustomTkinter to its own canvas,
        which is exactly why the top bar's 刷新 / 搜索 buttons work. So the row
        is one button: the glyph and label live in its text, and the reference's
        3px green selection bar becomes a 3px left border.
        """
        item = ctk.CTkButton(
            parent,
            text=("%s   %s" % (glyph, text)),
            command=command,
            fg_color=self.SIDE_ACTIVE if active else "transparent",
            hover_color=self.SIDE_HOVER,
            text_color=self.SIDE_TXT_HI if active else self.SIDE_TXT,
            font=_font(13, "bold" if active else "normal"),
            anchor="w",
            corner_radius=6,
            height=38,
            border_width=3 if active else 0,
            border_color=self.ACCENT if active else self.SIDE_BG,
        )
        item.pack(fill="x", pady=1)
        item._nav_active = active
        item._nav_text = text
        item._nav_glyph = glyph
        return item

    def _switch_page(self, page_name: str):
        """Switch to the specified page."""
        if page_name == self._current_page:
            return
        # Update nav item states. Each row is one CTkButton (see _nav_item), so
        # the selected look is rebuilt by configuring the button itself: fill,
        # text colour, weight, and a 3px left border as the selection bar.
        for name, item in self.nav_items.items():
            is_active = name == page_name
            item._nav_active = is_active
            item.configure(
                fg_color=self.SIDE_ACTIVE if is_active else "transparent",
                text_color=self.SIDE_TXT_HI if is_active else self.SIDE_TXT,
                font=_font(13, "bold" if is_active else "normal"),
                border_width=3 if is_active else 0,
                border_color=self.ACCENT if is_active else self.SIDE_BG,
            )

        # Hide current page, show new page
        if self._current_page in self.pages:
            self.pages[self._current_page].pack_forget()
        self._current_page = page_name
        if page_name == "下载工坊":
            self.workshop_footer.pack(side="bottom", fill="x", pady=(10, 0))
        else:
            self.workshop_footer.pack_forget()
        if page_name not in self.pages:
            # Build on first visit; the builder registers the page in self.pages.
            self._create_page(page_name)
        self.pages[page_name].pack(fill="both", expand=True)

    def _scan_exports(self):
        """Every export folder, classified, with its disk cost.

        Three kinds show up on a real machine and the UI must not blur them:

          done    -- holds a published .epub; this is what the reader wants
          partial -- a `.work` tree: the resume scratch space. MEASURED on this
                     machine: 5 of 12 folders were `.work`, 677 MB, invisible
                     in the old list. Deleting one is safe -- it only costs the
                     ability to resume, and a re-download starts from zero.
          stale   -- `_stale-*` leftovers from a superseded workspace. Nothing
                     reads them; they are pure reclaimable space.

        Each row is (name, size_mb, mtime, kind, path).
        """
        rows = []
        try:
            OUTPUT.mkdir(parents=True, exist_ok=True)
            for entry in sorted(OUTPUT.iterdir(), key=lambda p: p.stat().st_mtime,
                                reverse=True):
                if not entry.is_dir():
                    continue
                try:
                    total = sum(f.stat().st_size
                                for f in entry.rglob("*") if f.is_file())
                except OSError:
                    total = 0
                mtime = datetime.datetime.fromtimestamp(entry.stat().st_mtime)
                if entry.name.endswith(".work"):
                    kind = "partial"
                elif entry.name.startswith("_stale-"):
                    kind = "stale"
                else:
                    # A finished-looking folder with no .epub is a download that
                    # never completed: on this machine 无名之町-3300020514 sat
                    # there empty and still looked like a book in the list.
                    kind = "done" if next(entry.glob("*.epub"), None) else "failed"
                rows.append((entry.name, total / 1048576.0, mtime, kind, entry))
        except OSError:
            pass
        return rows

    def _read_history(self):
        """DONE lines from every worker log, newest first: (stamp, summary).

        Two mismatched conventions existed before this fix: the worker writes
        per-book logs (desktop-<bookId>.log) whose DONE line carries a PATH, and
        the history page read only desktop-general.log expecting a JSON payload.
        The page was therefore always empty no matter how many downloads
        succeeded -- this machine's first download had DONE/EPUB/IMPORT_BUNDLE
        lines sitting in desktop-26796447.log while the page read a file that
        never receives them.

        Both shapes are accepted now, and every desktop-*.log is scanned:
          DONE {json with title/chapters}   -> the payload the page was built for
          DONE <path>                       -> what the worker actually prints
        """
        rows = []
        try:
            if not LOG_DIR.is_dir():
                return rows
            logs = sorted(LOG_DIR.glob("desktop-*.log"))
            # newest file first, so a book downloaded today outranks one from
            # last week even before the per-line sort below
            logs.sort(key=lambda p: p.stat().st_mtime, reverse=True)
            for log_path in logs:
                try:
                    text = log_path.read_text(encoding="utf-8", errors="replace")
                except OSError:
                    continue
                for line in text.splitlines():
                    if not line.startswith("DONE "):
                        continue
                    body = line[5:].strip()
                    try:
                        payload = json.loads(body)
                        title = str(payload.get("title") or "未知书名")
                        chapters = payload.get("chapters") or payload.get("total") or "?"
                        rows.append(("完成", f"{title} · {chapters} 章"))
                        continue
                    except (ValueError, TypeError):
                        pass
                    # the path form: name the book from the export folder, and
                    # say which artifact was produced
                    p = Path(body.replace("/", "\\"))
                    book = p.parent.name if p.parent.name else body
                    if book.endswith(".work"):
                        book = book[:-5]
                    artifact = "EPUB" if body.lower().endswith(".epub") else (
                        "导入包" if body.lower().endswith(".zip") else "文件")
                    # strip a bookId suffix for display, as the scan page does
                    display = re.sub(r"-\d{6,}$", "", book) or book
                    rows.append(("完成", f"{display} · {artifact}"))
        except OSError:
            pass
        # newest first by the file they came from; within one file, last line wins
        return list(reversed(rows))[:200]

    def _open_export(self, name: str):
        """Open one export folder; the name comes from our own scan."""
        safe = Path(name).name  # never trust more than the basename
        target = OUTPUT / safe
        if target.is_dir():
            os.startfile(str(target))

    def _create_page(self, page_name: str):
        """Create or REFRESH page content.

        All pages live under the same content area (self.page_host, the frame
        below the top bar). The download workshop is built eagerly in _build.

        The three data pages (bookshelf / history / statistics)
        rebuild EVERY visit: their content is a snapshot of disk and log state,
        and a first-visit cache showed the user yesterday's emptiness after a
        fresh download had landed -- exports dir had the EPUB, the page said
        nothing was there. Rebuilding is cheap (a handful of rows from a log
        scan); being wrong was not.
        """
        builders = {
            "我的书架": self._create_bookshelf_page,
            "下载记录": self._create_download_history_page,
            "运行记录": self._create_run_log_page,
            "存储占用": self._create_statistics_page,
            "设置": self._create_settings_page,
        }
        builder = builders.get(page_name)
        if builder is None:
            return
        if page_name in self.pages:
            # destroy the stale snapshot so the builder starts clean; _page_scaffold
            # re-registers the new frame under the same key
            self.pages[page_name].destroy()
            del self.pages[page_name]
        builder(self.page_host)

    def _page_scaffold(self, host, title: str):
        """Shared chrome for the non-workshop pages: heading + one card.

        The card lives inside a scrollable frame. On a short window the page
        content is taller than the viewport -- the download card's fields, the
        statistics row, a long shelf -- and the bottom was simply cut off with
        no way to reach it. Scrolling the page (not the card) is the fix; the
        heading stays pinned because only the card area scrolls.
        """
        page = ctk.CTkFrame(host, fg_color=self.BG, corner_radius=0)
        self.pages[title] = page
        head = ctk.CTkFrame(page, fg_color="transparent")
        head.pack(fill="x")
        ctk.CTkLabel(head, text=title, text_color=self.INK,
                     font=_font(18, "bold")).pack(side="left")
        ctk.CTkFrame(page, height=1, fg_color=self.HAIRLINE).pack(fill="x", pady=(12, 0))

        scroll = self._scrollable(
            page, fg_color=self.BG, corner_radius=0,
            scrollbar_button_color=self.HAIRLINE,
            scrollbar_button_hover_color=self.ACCENT_TINT)
        scroll.pack(fill="both", expand=True, pady=(14, 0))

        card = ctk.CTkFrame(scroll, fg_color=self.CARD, corner_radius=self.RADIUS,
                            border_width=1, border_color=self.HAIRLINE)
        card.pack(fill="x", expand=True)
        return page, card

    def _refresh_page(self, page_name: str):
        """Rebuild a page in place, so deletes and new downloads show up."""
        old = self.pages.pop(page_name, None)
        if old is not None:
            old.pack_forget()
            old.destroy()
        self._create_page(page_name)
        if page_name in self.pages:
            self.pages[page_name].pack(fill="both", expand=True)

    def _create_bookshelf_page(self, host):
        """书架 = 微信里的真书架（可下载）+ 本机已导出（可清理）。

        The shelf half is the honest "我的书架": the account's own books, each
        clickable straight into a download, exactly like a search result. The
        export half below it is what this machine holds, with the reclaim and
        delete tools the disk needed.
        """
        page, card = self._page_scaffold(self.page_host, "我的书架")

        # ---- half 1: the real WeRead shelf --------------------------------
        head = ctk.CTkFrame(card, fg_color="transparent")
        head.pack(fill="x", padx=16, pady=(14, 0))
        ctk.CTkLabel(head, text="微信书架", text_color=self.INK,
                     font=_font(13, "bold")).pack(side="left")
        ctk.CTkLabel(head, text="点书名即可下载，与搜索结果一致",
                     text_color=self.FAINT, font=_font(11)).pack(side="left", padx=(10, 0))
        self._quiet_button(head, "刷新书架", 84, self.load_shelf).pack(side="right")

        self.shelf_frame = _ShelfCanvas(card, self)
        self.shelf_frame.pack(fill="x", padx=14, pady=(10, 0))
        self.shelf_frame.configure(height=210)
        self.shelf_frame.show_empty("正在读取微信书架…")
        self.load_shelf()

        # ---- half 2: what this machine already holds ----------------------
        rows = self._scan_exports()
        if not rows:
            return
        ctk.CTkFrame(card, height=1, fg_color=self.HAIRLINE).pack(
            fill="x", padx=16, pady=(14, 0))
        head2 = ctk.CTkFrame(card, fg_color="transparent")
        head2.pack(fill="x", padx=16, pady=(10, 0))
        ctk.CTkLabel(head2, text="本机已导出", text_color=self.INK,
                     font=_font(13, "bold")).pack(side="left")
        ctk.CTkLabel(head2, text="删除会永久移除文件，请谨慎",
                     text_color=self.FAINT, font=_font(11)).pack(side="left", padx=(10, 0))

        done = [r for r in rows if r[3] == "done"]
        failed = [r for r in rows if r[3] == "failed"]
        reclaimable = [r for r in rows if r[3] in ("partial", "stale", "failed")]
        reclaim_mb = sum(r[1] for r in reclaimable)

        if reclaimable:
            bar = ctk.CTkFrame(card, fg_color=self.AMBER_TINT, corner_radius=6)
            bar.pack(fill="x", padx=14, pady=(10, 0))
            what = []
            if failed:
                what.append("%d 个未完成" % len(failed))
            if len(rows) - len(done) - len(failed):
                what.append("%d 个半成品或残留"
                            % (len(rows) - len(done) - len(failed)))
            ctk.CTkLabel(bar, text="可回收 %.0f MB：%s，清理不影响已完成的书。"
                         % (reclaim_mb, "、".join(what)),
                         text_color=self.AMBER, font=_font(12),
                         anchor="w").pack(side="left", fill="x", expand=True,
                                          padx=14, pady=10)
            self._quiet_button(bar, "全部清理", 96,
                               lambda: self._delete_exports(reclaimable)
                               ).pack(side="right", padx=(0, 14))

        local = self._scrollable(card, fg_color=self.CARD, corner_radius=0)
        local.pack(fill="both", expand=True, padx=8, pady=(8, 10))
        for name, size_mb, mtime, kind, path in rows:
            self._build_local_row(local, name, size_mb, kind, path)

    def _build_local_row(self, parent, name, size_mb, kind, path):
        """One row of the on-machine export list (delete / 删想法 / open)."""
        row = ctk.CTkFrame(parent, fg_color="transparent", height=44)
        row.pack(fill="x", pady=1)
        row.pack_propagate(False)
        if kind == "done":
            glyph, tint = "▤", self.GREEN
        elif kind == "failed":
            glyph, tint = "⚠", self.RED
        elif kind == "partial":
            glyph, tint = "◔", self.AMBER
        else:
            glyph, tint = "⌫", self.FAINT
        ctk.CTkLabel(row, text=glyph, width=30, text_color=tint,
                     font=_font(13)).pack(side="left")
        suffix = {"done": "", "failed": "（未完成）",
                  "partial": "（半成品）", "stale": "（残留）"}[kind]
        ctk.CTkLabel(row, text=name + suffix,
                     text_color=self.INK if kind == "done" else self.FAINT,
                     anchor="w", font=_font(12)
                     ).pack(side="left", fill="x", expand=True)

        thoughts_mb = 0.0
        if kind == "done":
            reviews = path / "reviews.jsonl"
            if reviews.is_file():
                try:
                    thoughts_mb = reviews.stat().st_size / 1048576.0
                except OSError:
                    thoughts_mb = 0.0
        if thoughts_mb >= 1.0:
            ctk.CTkLabel(row, text="想法 %.0f MB" % thoughts_mb,
                         text_color=self.AMBER, font=_font(11)
                         ).pack(side="right", padx=(0, 8))
        ctk.CTkLabel(row, text="%.1f MB" % size_mb, text_color=self.FAINT,
                     font=_font(11)).pack(side="right", padx=(0, 6))

        ctk.CTkButton(row, text="删除", width=48, height=26,
                      corner_radius=6, fg_color=self.CARD,
                      hover_color=self.RED_TINT,
                      border_width=1, border_color="#D5D9DF",
                      text_color=self.RED, font=_font(11),
                      command=lambda r=(name, size_mb, None, kind, path):
                      self._delete_exports([r])
                      ).pack(side="right", padx=(0, 4))
        if thoughts_mb >= 1.0:
            ctk.CTkButton(row, text="删想法", width=60, height=26,
                          corner_radius=6, fg_color=self.CARD,
                          hover_color=self.AMBER_TINT,
                          border_width=1, border_color="#D5D9DF",
                          text_color=self.AMBER, font=_font(11),
                          command=lambda p=path: self._delete_thoughts(p)
                          ).pack(side="right", padx=(0, 4))
        ctk.CTkButton(row, text="打开", width=48, height=26,
                      corner_radius=6, fg_color=self.CARD, hover_color=self.SUNKEN,
                      border_width=1, border_color="#D5D9DF", text_color=self.MUTED,
                      font=_font(11),
                      command=lambda n=name: self._open_export(n)
                      ).pack(side="right")

    def load_shelf(self):
        """Ask the worker for the account's shelf; the reply lands on the queue."""
        if self._is_busy():
            self.status.set("当前有任务正在运行，等它结束再刷新书架。")
            return
        if not self._start_worker(["--shelf"], "shelf", "正在读取微信书架…"):
            self.status.set("书架读取没有启动。请检查登录状态后重试。")
            self._show_shelf_error()

    def _show_shelf_error(self):
        if not hasattr(self, "shelf_frame") or not self.shelf_frame.winfo_exists():
            return
        self.shelf_frame.show_empty(
            "书架读取失败。请检查登录状态，再点「刷新书架」重试。")

    def _show_shelf(self, rows):
        """Render the account's shelf into the shelf frame."""
        if not hasattr(self, "shelf_frame") or not self.shelf_frame.winfo_exists():
            return
        if not rows:
            self.shelf_frame.show_empty(
                "书架是空的，或登录状态已过期。点「刷新书架」重试，或先「检查登录」。")
            return
        self.shelf_frame.rows_changed(rows)
        for book in rows:
            self._register_shelf_row(book)
        self.status.set("已读取微信书架，共 %d 本。" % len(rows))

    def _register_shelf_row(self, book):
        """Ask for a shelf row's cover; the row itself is canvas items."""
        book_id = str(book.get("bookId") or "")
        url = str(book.get("cover") or "").strip()
        if book_id and url:
            self._request_shelf_cover(book_id, url)

    def _request_shelf_cover(self, book_id, url):
        """Load a cover in the background; failures leave the placeholder."""
        # 解码框跟随缩放：槽位画多大图就解多大，高 DPI 不拿 1x 小图放大发虚（#94）。
        box = self.shelf_frame.cover_decode_box()

        def fetch():
            image = None
            try:
                response = requests.get(url, timeout=(5, 15))
                response.raise_for_status()
                if len(response.content) <= 8 * 1024 * 1024:
                    image = _decode_cover(response.content, box)
            except Exception:
                image = None
            self.events.put(("shelf-cover", (book_id, image)))
        threading.Thread(target=fetch, daemon=True).start()

    def _download_from_shelf(self, book_id, title):
        """Pick a shelf book and go straight to the download confirmation.

        Deliberately does NOT wait for the book-info fetch: the click means
        "download this", so the confirmation comes up immediately and the
        detail pane fills in behind it. export() owns the busy check and says
        so itself, which is a clearer answer than silently doing nothing.
        """
        if not book_id:
            return
        self._select_book({"bookId": book_id, "title": title})
        self._switch_page("下载工坊")
        self.export()

    def _delete_thoughts(self, path):
        """Drop a finished book's note data but keep its EPUB.

        MEASURED on this machine: 超神机械师-19480992 held a 183 MB
        reviews.jsonl next to a 10 MB EPUB -- 18x the book itself, for notes
        most readers never open. Deleting that single file gives back almost
        the whole folder while the readable book stays.

        The legacy `.weread.zip` import bundle (no longer produced as of
        2026-10-22) embedded its own copy of the notes, so old folders may still
        hold one; it goes too. The reader can re-download notes later with the
        notes mode on.
        """
        folder = Path(path)
        targets = [folder / "reviews.jsonl", folder / "*.weread.zip"]
        victims, total = [], 0
        for pattern in targets:
            try:
                if pattern.name.startswith("*"):
                    found = list(folder.glob(pattern.name))
                else:
                    found = [pattern] if pattern.is_file() else []
                for f in found:
                    size = f.stat().st_size
                    victims.append((f, size))
                    total += size
            except OSError:
                continue
        if not victims:
            self.status.set("这本书没有可删除的想法数据。")
            return
        mb = total / 1048576.0
        if not self._ask("askyesno", "删除想法数据",
                         "删除《%s》的想法数据（约 %.0f MB）？\n\n"
                         "EPUB 正文和划线会完整保留，只丢想法正文与打包副本；\n"
                         "之后选「注释和想法」重新下载可以再取回。\n\n继续吗？"
                         % (folder.name, mb)):
            return
        removed, failed = 0, 0
        for f, _size in victims:
            try:
                f.unlink()
                removed += 1
            except Exception as exc:
                failed += 1
                self._persist_log("[DELETE_THOUGHTS_FAILED] %s: %s" % (f, exc))
        if removed:
            self._persist_log("[DELETE_THOUGHTS] %s: removed %d file(s), %.0f MB"
                              % (folder.name, removed, mb))
        self._refresh_page("我的书架")
        if failed:
            self.status.set("想法数据已删除，但有 %d 个文件删除失败（可能仍被占用）。" % failed)
        else:
            self.status.set("已删除《%s》的想法数据，回收约 %.0f MB，EPUB 保留。"
                            % (folder.name, mb))

    def _delete_exports(self, rows):
        """Delete export folders after a confirmation that says what is lost.

        The confirmation is not decoration. Deleting a finished book removes
        its EPUB permanently, while deleting a .work tree only costs the
        ability to resume, so the two must not share one wording.
        """
        if not rows:
            return
        finished = [r for r in rows if r[3] == "done"]
        others = [r for r in rows if r[3] != "done"]
        total_mb = sum(r[1] for r in rows)

        if finished and others:
            message = ("将删除 %d 项，共约 %.0f MB。\n\n"
                       "其中 %d 本是已完成的书（EPUB 会永久删除），"
                       "%d 项是半成品或残留。\n\n继续吗？"
                       % (len(rows), total_mb, len(finished), len(others)))
        elif finished:
            if len(finished) == 1:
                message = ("删除《%s》？\n\n它的 EPUB 和全部附带数据会永久删除，"
                           "无法恢复。\n\n继续吗？" % finished[0][0])
            else:
                message = ("删除 %d 本已完成的书？\n\n它们的 EPUB 会永久删除，"
                           "共约 %.0f MB，无法恢复。\n\n继续吗？"
                           % (len(finished), total_mb))
        else:
            message = ("清理 %d 项半成品或残留，共约 %.0f MB？\n\n"
                       "已完成的书不受影响；下次下载同一本书会从头开始，"
                       "不能续传。\n\n继续吗？" % (len(others), total_mb))

        if not self._ask("askyesno", "确认删除", message):
            return

        removed, failed = [], []
        for name, _size, _mtime, _kind, path in rows:
            try:
                shutil.rmtree(str(path))
                removed.append(name)
            except Exception as exc:
                failed.append((name, str(exc)))
                self._persist_log("[DELETE_FAILED] %s: %s" % (name, exc))
        if removed:
            self._persist_log("[DELETE] removed %d export folder(s): %s"
                              % (len(removed), ", ".join(removed)))
        self._refresh_page("我的书架")
        if failed:
            self.status.set("已删除 %d 项，%d 项删除失败（可能仍被占用），详见技术日志。"
                            % (len(removed), len(failed)))
        else:
            self.status.set("已删除 %d 项，回收约 %.0f MB。"
                            % (len(removed), total_mb))

    def _create_download_history_page(self, host):
        """下载记录：the worker log's DONE lines, newest first."""
        page, card = self._page_scaffold(self.page_host, "下载记录")
        rows = self._read_history()
        if not rows:
            ctk.CTkLabel(card, text="还没有下载记录。\n\n每次完成的下载会在这里留一条。",
                         text_color=self.FAINT, font=_font(13), justify="center"
                         ).pack(expand=True)
            return
        list_frame = self._scrollable(card, fg_color=self.CARD, corner_radius=0)
        list_frame.pack(fill="both", expand=True, padx=12, pady=10)
        for stamp, line in rows:
            row = ctk.CTkFrame(list_frame, fg_color="transparent")
            row.pack(fill="x", pady=2)
            ctk.CTkLabel(row, text=stamp, text_color=self.GREEN, width=130,
                         font=_font(11, "normal", MONO), anchor="w").pack(side="left")
            ctk.CTkLabel(row, text=line, text_color=self.MUTED, anchor="w",
                         font=_font(12)).pack(side="left", fill="x", expand=True)

    def _record_run_line(self, value: str):
        """把一条 worker 行翻成大白话后追加到运行记录（issue #99）。

        只有翻得出来的行才上屏；技术细节照旧由 _log 落盘。缓存封顶 200 条，
        切页后从缓存重建，不丢内容、也不会无限吃内存。
        """
        text = _plain_run_line(value)
        if not text:
            return
        stamp = time.strftime("%H:%M:%S")
        self._run_log.append("[%s] %s" % (stamp, text))
        if len(self._run_log) > 200:
            del self._run_log[:-200]
        self._refresh_run_log_box()

    def _refresh_run_log_box(self):
        """运行记录页可见才刷新文本框；不可见时只更新缓存，切回来再重建。"""
        box = getattr(self, "_run_log_box", None)
        if box is None or not box.winfo_exists():
            return
        try:
            box.configure(state="normal")
            box.delete("1.0", "end")
            if self._run_log:
                box.insert("end", "\n".join(self._run_log) + "\n")
            else:
                box.insert("end", "还没有运行记录。开始一次下载后，这里会实时显示进度。")
            box.configure(state="disabled")
            box.see("end")
        except Exception:
            pass

    def _create_run_log_page(self, host):
        """运行记录：worker 消息的「大白话」实时视图（issue #99）。

        与技术日志分开：这里只说人话，原始日志（[SERVICE]/堆栈/接口返回）
        仍由「查看技术日志」打开的文件保留，供排查问题。
        """
        page, card = self._page_scaffold(self.page_host, "运行记录")
        holder = ctk.CTkFrame(card, fg_color=self.CARD)
        holder.pack(fill="both", expand=True, padx=12, pady=(10, 4))
        box = tk.Text(holder, wrap="word", height=20, bd=0,
                      fg=self.INK, bg=self.SUNKEN, insertbackground=self.INK,
                      font=_font(12, family=MONO), spacing1=2, spacing3=2)
        box.pack(side="left", fill="both", expand=True)
        bar = ctk.CTkScrollbar(holder, orientation="vertical", command=box.yview,
                               button_color=self.HAIRLINE,
                               button_hover_color=self.ACCENT_TINT,
                               fg_color="transparent")
        bar.pack(side="right", fill="y")
        box.configure(yscrollcommand=bar.set)
        box.configure(state="disabled")
        self._run_log_box = box
        self._refresh_run_log_box()
        ctk.CTkLabel(card, text="这里只显示看得懂的进度；排查问题请点下载卡片里的「查看技术日志」。",
                     text_color=self.FAINT, anchor="w", font=_font(11),
                     wraplength=560, justify="left").pack(anchor="w", padx=12, pady=(0, 10))
        # 页面被重建（切走再切回）时旧文本框失效，缓存里的内容会在上面重建出来。

    def _create_statistics_page(self, host):
        """存储占用：exports 目录占了多少、能回收多少。

        这页原来叫「统计分析」，点进去却是磁盘清理——名字承诺的是阅读/划线统计，
        内容给的是空间回收，而且和书架页那条「可回收」横幅是同一件事。改名为它
        实际做的事。
        """
        page, card = self._page_scaffold(self.page_host, "存储占用")
        rows = self._scan_exports()
        done = [r for r in rows if r[3] == "done"]
        failed = [r for r in rows if r[3] == "failed"]
        reclaimable = [r for r in rows if r[3] in ("partial", "stale", "failed")]
        total_mb = sum(r[1] for r in rows)
        reclaim_mb = sum(r[1] for r in reclaimable)
        # Note data is the other half of the real cost: 183 MB beside a 10 MB
        # EPUB on this machine. Show it so "where did my disk go" has an answer.
        thoughts_mb = 0.0
        for _n, _s, _m, kind, path in rows:
            if kind == "done":
                reviews = path / "reviews.jsonl"
                if reviews.is_file():
                    try:
                        thoughts_mb += reviews.stat().st_size / 1048576.0
                    except OSError:
                        pass
        newest = max((r[2] for r in done), default=None)
        stats = ctk.CTkFrame(card, fg_color="transparent")
        stats.pack(fill="x", padx=18, pady=(16, 8))
        for key, value, tint in (("已完成的书", str(len(done)), self.GREEN),
                                 ("想法数据", "%.0f MB" % thoughts_mb, self.AMBER),
                                 ("占用总计", "%.1f MB" % total_mb, self.AMBER),
                                 ("可回收", "%.1f MB" % reclaim_mb,
                                  self.RED if reclaim_mb > 200 else self.GREEN)):
            box = ctk.CTkFrame(stats, fg_color=self.SUNKEN, corner_radius=6)
            box.pack(side="left", fill="x", expand=True, padx=(0, 12))
            ctk.CTkLabel(box, text=key, text_color=self.FAINT, height=1,
                         font=_font(11)).pack(anchor="w", padx=14, pady=(10, 2))
            ctk.CTkLabel(box, text=value, text_color=tint, height=1,
                         font=_font(17, "bold")).pack(anchor="w", padx=14, pady=(0, 10))
        if newest:
            ctk.CTkLabel(card, text="最近完成：%s" % newest.strftime("%Y-%m-%d %H:%M"),
                         text_color=self.FAINT, font=_font(12), anchor="w"
                         ).pack(anchor="w", padx=18, pady=(4, 0))

        note = "这些数字来自本机导出目录的实时扫描。"
        if reclaim_mb > 200:
            note += ("\n\n可回收 %.0f MB 是未完成、半成品与残留目录，"
                     "在「我的书架」里可以安全清理。" % reclaim_mb)
        if thoughts_mb > 100:
            note += ("\n\n想法数据占 %.0f MB（想法与划线的原始数据、打包副本）；"
                     "在「我的书架」里对某本书点「删想法」可只释放这部分，保留 EPUB。"
                     % thoughts_mb)
        ctk.CTkLabel(card, text=note, text_color=self.FAINT, font=_font(12),
                     justify="left").pack(anchor="w", padx=18, pady=(8, 16))

    def _create_settings_page(self, host):
        """设置：real, small, and honest about what each item does."""
        page, card = self._page_scaffold(self.page_host, "设置")

        def folder_row(label, path, opener):
            row = ctk.CTkFrame(card, fg_color="transparent")
            row.pack(fill="x", padx=18, pady=(12, 0))
            ctk.CTkLabel(row, text=label, text_color=self.INK, anchor="w",
                         font=_font(13, "bold")).pack(fill="x")
            ctk.CTkLabel(row, text=str(path), text_color=self.FAINT, anchor="w",
                         font=_font(11, "normal", MONO), wraplength=560,
                         justify="left").pack(fill="x")
            self._quiet_button(row, "打开文件夹", 110, opener).pack(anchor="w", pady=(6, 0))

        folder_row("下载目录", OUTPUT, self.open_output)
        folder_row("技术日志", LOG_DIR, self.open_logs)
        ctk.CTkFrame(card, height=1, fg_color=self.HAIRLINE).pack(fill="x", padx=18, pady=(14, 0))
        ctk.CTkLabel(card, text="登录", text_color=self.INK, anchor="w",
                     font=_font(13, "bold")).pack(anchor="w", padx=18, pady=(12, 0))
        ctk.CTkLabel(card, text="扫码凭证只保存在本机。「退出登录」会让你选范围："
                                "仅退出会话保留 api_key，彻底清除则两个凭证文件都删。",
                     text_color=self.FAINT, anchor="w", font=_font(12),
                     wraplength=560, justify="left").pack(anchor="w", padx=18, pady=(2, 0))
        ctk.CTkFrame(card, height=1, fg_color=self.HAIRLINE).pack(fill="x", padx=18, pady=(14, 0))
        ctk.CTkLabel(card, text="标注方式", text_color=self.INK, anchor="w",
                     font=_font(13, "bold")).pack(anchor="w", padx=18, pady=(12, 0))
        ctk.CTkLabel(card, text="默认「注释和想法」：正文只留角标，注释与想法收进书末附录。"
                                "每本书下载前都可以在下载卡片里改。",
                     text_color=self.FAINT, anchor="w", font=_font(12),
                     wraplength=560, justify="left").pack(anchor="w", padx=18, pady=(2, 0))
        ctk.CTkFrame(card, height=1, fg_color=self.HAIRLINE).pack(fill="x", padx=18, pady=(14, 0))
        ctk.CTkLabel(card, text="译文", text_color=self.INK, anchor="w",
                     font=_font(13, "bold")).pack(anchor="w", padx=18, pady=(12, 0))
        ctk.CTkLabel(card, text="微信读书给外文书配的机器翻译就在正文里，每段原文后面跟着译文；"
                                "随书样式表默认把译文藏起来。导出时留哪一半在下载卡片的"
                                "「译文」里选（默认双语）；没有译文的书（中文书、未生成译本）"
                                "不受影响，三种模式结果一致。",
                     text_color=self.FAINT, anchor="w", font=_font(12),
                     wraplength=560, justify="left").pack(anchor="w", padx=18, pady=(2, 0))
        btns = ctk.CTkFrame(card, fg_color="transparent")
        btns.pack(fill="x", padx=18, pady=(8, 16))
        self._quiet_button(btns, "登录 / 切换账号", 136, self.open_login).pack(side="left")
        self._quiet_button(btns, "检查登录状态", 118, self.check_auth).pack(side="left", padx=(8, 0))
        self._quiet_button(btns, "准备下载凭证", 118,
                           lambda: self._switch_page("下载工坊")).pack(side="left", padx=(8, 0))
        ctk.CTkFrame(card, height=1, fg_color=self.HAIRLINE).pack(fill="x", padx=18, pady=(14, 0))
        ctk.CTkLabel(card, text="下载完成", text_color=self.INK, anchor="w",
                     font=_font(13, "bold")).pack(anchor="w", padx=18, pady=(12, 0))
        # issue #97：完成后直接在资源管理器里定位成品 EPUB。默认关闭——自动弹
        # 窗口对批量下载是打扰，只有明确勾选的人才需要。
        self.open_when_done_var = ctk.BooleanVar(
            value=bool(self._prefs.get("open_output_when_done")))
        self.open_when_done_box = ctk.CTkCheckBox(
            card, text="下载完成后在资源管理器里定位成品 EPUB",
            variable=self.open_when_done_var, height=28,
            corner_radius=6, border_width=1, border_color="#D5D9DF",
            fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
            text_color=self.INK, font=_font(12),
            command=self._save_open_when_done)
        self.open_when_done_box.pack(anchor="w", padx=18, pady=(8, 4))
        ctk.CTkLabel(card, text="队列下载在整个队列结束后定位一次，不会每本都弹。",
                     text_color=self.FAINT, anchor="w", font=_font(11),
                     wraplength=560, justify="left").pack(anchor="w", padx=18, pady=(0, 8))
        ctk.CTkFrame(card, height=1, fg_color=self.HAIRLINE).pack(fill="x", padx=18, pady=(14, 0))
        ctk.CTkLabel(card, text="版本与更新", text_color=self.INK, anchor="w",
                     font=_font(13, "bold")).pack(anchor="w", padx=18, pady=(12, 0))
        ctk.CTkLabel(card, text="当前版本 v%s。检查更新需要联网；覆盖安装会保留导出与登录信息。"
                     % _version.APP_VERSION,
                     text_color=self.FAINT, anchor="w", font=_font(12),
                     wraplength=560, justify="left").pack(anchor="w", padx=18, pady=(2, 0))
        self.check_update_button = self._quiet_button(
            card, "检查更新", 110, self._check_for_update)
        self.check_update_button.pack(anchor="w", padx=18, pady=(8, 16))

    def _ask(self, kind: str, title: str, message: str, **kwargs) -> bool | str | None:
        """Run a modal dialog with the main window as its parent, and log it.

        A modal takes over the Tk main loop until the user answers, so the
        window stops pumping messages and Windows paints it as "(未响应)". Two
        things reduce that risk: parenting the dialog to the root (so it centres
        and raises instead of hiding behind the window), and writing a marker
        line to the log so a stall that *was* a dialog is provable afterwards
        rather than guessed at.

        It also raises self._modal_depth for the duration. The stall watchdog
        cannot otherwise tell "the user has not answered a dialog yet" from
        "the main thread is wedged": during a GUI pass, dialog waits produced
        87 s and 78 s entries that looked exactly like the real 95 s startup
        stall, and the genuine one was buried in that noise.
        """
        self._persist_log("[MODAL:%s] %s | %s" % (kind, title, message.splitlines()[0]))
        self._modal_depth += 1
        try:
            return getattr(messagebox, kind)(title, message, parent=self.root, **kwargs)
        except Exception:
            return False
        finally:
            self._modal_depth -= 1

    def _show_notice(self, title: str, message: str) -> None:
        """正文式说明框：左对齐、按窗口宽度换行。

        messagebox 的正文宽度固定，中文按字符折行，「·」列表换行后第二行会
        顶回最左边，几段话挤在一起就像排版歪了。说明类消息统一走这里。
        """
        dialog = ctk.CTkToplevel(self.root)
        dialog.title(title)
        dialog.transient(self.root)
        dialog.resizable(False, False)
        dialog.grab_set()
        self._persist_log("[NOTICE] %s | %s" % (title, message.splitlines()[0]))
        self._modal_depth += 1
        try:
            label = ctk.CTkLabel(dialog, text=message, text_color=self.INK,
                                 justify="left", anchor="w", font=_font(12),
                                 wraplength=520)
            label.pack(anchor="w", padx=24, pady=(20, 16))
            row = ctk.CTkFrame(dialog, fg_color="transparent")
            row.pack(fill="x", padx=24, pady=(0, 16))
            ctk.CTkButton(row, text="确定", width=88, height=32, corner_radius=6,
                          fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
                          text_color="#FFFFFF", font=_font(12),
                          command=dialog.destroy).pack(side="right")
            dialog.protocol("WM_DELETE_WINDOW", dialog.destroy)
            dialog.update_idletasks()
            dialog.geometry("+%d+%d" % (
                self.root.winfo_rootx()
                + (self.root.winfo_width() - dialog.winfo_width()) // 2,
                self.root.winfo_rooty()
                + (self.root.winfo_height() - dialog.winfo_height()) // 2))
            dialog.wait_window()
        finally:
            self._modal_depth -= 1

    def _ask_choice(self, title: str, message: str, options) -> str | None:
        """Offer explicit scopes; closing or failing the dialog cancels."""
        dialog = None
        result = None
        self._modal_depth += 1
        try:
            dialog = ctk.CTkToplevel(self.root)
            dialog.title(title)
            dialog.transient(self.root)
            dialog.resizable(False, False)
            def choose(value):
                nonlocal result
                result = value
                dialog.destroy()
            ctk.CTkLabel(dialog, text=message, text_color=self.INK, justify="left",
                         wraplength=520, font=_font(12)).pack(padx=24, pady=(20, 16))
            row = ctk.CTkFrame(dialog, fg_color="transparent")
            row.pack(fill="x", padx=24, pady=(0, 16))
            for label, value in options:
                self._quiet_button(row, label, 120, lambda value=value: choose(value)).pack(side="left", padx=4)
            cancel = self._quiet_button(row, "取消", 88, lambda: choose(None))
            cancel.pack(side="right", padx=4)
            dialog.protocol("WM_DELETE_WINDOW", lambda: choose(None))
            dialog.bind("<Escape>", lambda event: choose(None))
            dialog.grab_set()
            cancel.focus_set()
            dialog.wait_window()
            return result
        except Exception:
            return None
        finally:
            self._modal_depth -= 1
            if dialog is not None and dialog.winfo_exists():
                dialog.destroy()

    def _quiet_button(self, parent, text: str, width: int, command, **kwargs):
        """Secondary action: outlined on the card surface, never a filled slab."""
        return ctk.CTkButton(
            parent, text=text, width=width, height=34, command=command,
            corner_radius=self.RADIUS, fg_color=self.CARD,
            hover_color=self.SUNKEN, text_color=self.MUTED,
            border_width=1, border_color="#D5D9DF",
            font=_font(13), **kwargs)

    def _scrollable(self, parent, **kwargs):
        """CTkScrollableFrame：整像素步进，并在每次滚动后立刻把子窗口摆到位。

        Tk 的 Canvas 滚动分两步：先把画布可见区域按像素搬过去（BitBlt），再在
        idle 阶段移动里面的子窗口。快速拖动滚动条时，文字所在的子窗口还没搬，
        画布已经把新背景贴上了——看到的就是文字糊在旧位置。整像素步进只能减少
        半像素错位；真正要补的是第二步：在 yscrollcommand 里同步执行
        update_idletasks()，让子窗口每次滚动后立即移动。
        """
        frame = ctk.CTkScrollableFrame(parent, **kwargs)
        canvas = getattr(frame, "_parent_canvas", None)
        bar = getattr(frame, "_scrollbar", None)
        if canvas is None:
            return frame
        try:
            canvas.configure(yscrollincrement=24)
        except Exception:
            pass
        if bar is not None:
            def _sync_scroll(first, last):
                bar.set(first, last)
                try:
                    canvas.update_idletasks()
                except Exception:
                    pass
            try:
                canvas.configure(yscrollcommand=_sync_scroll)
            except Exception:
                pass
        return frame

    def _stat_card(self, parent, key: str, initial: str, tint: str):
        """One of the reference design's statistic cards: grey label, big number.

        The value is kept in a dict keyed by `key` so later updates go through
        _set_stat() instead of reaching into the widget tree.
        """
        card = ctk.CTkFrame(parent, fg_color=self.CARD, corner_radius=self.RADIUS,
                            border_width=1, border_color=self.HAIRLINE)
        card.pack(side="left", fill="both", expand=True, padx=(0, 12))
        ctk.CTkLabel(card, text=key, text_color=self.FAINT, height=1,
                     font=_font(11), anchor="w").pack(fill="x", padx=16, pady=(8, 1))
        value = ctk.CTkLabel(card, text=initial, text_color=tint, height=1,
                             font=_font(18, "bold"), anchor="w")
        value.pack(fill="x", padx=16, pady=(0, 8))
        return value

    def _build(self):
        # ---- overall structure: dark rail + white top bar + content -----
        self.root.configure(fg_color=self.BG)
        shell = ctk.CTkFrame(self.root, fg_color=self.BG, corner_radius=0)
        shell.pack(fill="both", expand=True)

        # ---- sidebar (the reference's dark rail) -------------------------
        side = ctk.CTkFrame(shell, width=216, corner_radius=0, fg_color=self.SIDE_BG)
        side.pack(side="left", fill="y")
        side.pack_propagate(False)

        # No brand block in the rail. The window title already carries the name,
        # and this used to repeat it a second time right beside it. The logo that
        # sat here was a CTkLabel painted with ACCENT -- a green "读" placeholder,
        # not the artwork in weread-app.ico, so it matched neither the shortcut
        # nor the title bar. One name and one icon, both in the title bar.

        ctk.CTkFrame(side, height=1, fg_color="#2A3646").pack(fill="x", padx=16, pady=(14, 10))

        nav = ctk.CTkFrame(side, fg_color="transparent")
        nav.pack(fill="both", expand=True, padx=10)
        self.nav_items = {}
        self.nav_items["下载工坊"] = self._nav_item(nav, "下载工坊", "◇", active=True,
                                                    command=lambda: self._switch_page("下载工坊"))
        self.nav_items["我的书架"] = self._nav_item(nav, "我的书架", "▤",
                                                    command=lambda: self._switch_page("我的书架"))
        self.nav_items["下载记录"] = self._nav_item(nav, "下载记录", "↺",
                                                    command=lambda: self._switch_page("下载记录"))
        self.nav_items["运行记录"] = self._nav_item(nav, "运行记录", "≡",
                                                    command=lambda: self._switch_page("运行记录"))
        self.nav_items["存储占用"] = self._nav_item(nav, "存储占用", "▥",
                                                    command=lambda: self._switch_page("存储占用"))

        # 分隔线必须放进 nav，不能打进 side。打进 side 会在 nav 已经 expand 之后
        # 再改它的高度：Tk 把行往上收，而 CustomTkinter 按钮内部画布不会跟着重排，
        # 结果是「设置」这行画在旧位置、可点区域在新位置——实测点文字没反应，得在
        # 文字上方约 30px 才点得到；点中之后这行又自己跳上去。留在 nav 里行高恒定，
        # 绘制位置和命中区域就永远一致。
        ctk.CTkFrame(nav, height=1, fg_color="#2A3646").pack(fill="x", padx=6, pady=8)
        self.nav_items["设置"] = self._nav_item(nav, "设置", "⚙",
                                                command=lambda: self._switch_page("设置"))

        # ---- right side: top bar + content ------------------------------
        main = ctk.CTkFrame(shell, fg_color=self.BG, corner_radius=0)
        main.pack(side="left", fill="both", expand=True)

        topbar = ctk.CTkFrame(main, height=52, corner_radius=0, fg_color=self.CARD)
        topbar.pack(fill="x")
        topbar.pack_propagate(False)
        # The global search lives in the top bar, as in the reference design;
        # it drives the same search() the old panel input did.
        self.search_entry = ctk.CTkEntry(
            topbar, placeholder_text="搜索书名、作者或关键词…", height=34,
            corner_radius=6, fg_color=self.SUNKEN, border_color="#DDE1E6",
            text_color=self.INK, font=_font(13))
        self.search_entry.pack(side="left", fill="x", expand=True,
                               padx=(24, 8), pady=(0, 0), ipadx=0)
        self.search_entry.bind("<Return>", lambda _event: self.search())
        self.search_button = ctk.CTkButton(
            topbar, text="搜索", width=60, height=34, command=self.search,
            corner_radius=6, fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
            text_color="#FFFFFF", font=_font(13))
        self.search_button.pack(side="left", pady=(0, 0))

        # 顶栏只留三件事：队列入口、账号、登录状态。原来「加入队列」「开始
        # 队列下载」也挤在这里，加上登录/刷新/状态一共七个按钮，125% 缩放下
        # 已经装不下（最后一个被压成 40 px 只露半个字），而且队列不是打开程序
        # 就要做的事。现在：加入队列在搜索结果卡片上，开始下载在队列面板里。
        self.queue_button = self._quiet_button(topbar, "队列 0 本", 96, self._show_queue)
        self.queue_button.configure(height=32)
        self.queue_button.pack(side="right", padx=(0, 10))
        # 账号按钮平时就是账号名；没登录时是「登录 / 切换账号」，点开扫码。
        # 用描边按钮而不是整块实心绿：顶栏只该有一个视觉重点（搜索）。
        self.login_button = self._quiet_button(
            topbar, "登录 / 切换账号", 132, self.open_login)
        self.login_button.configure(height=32)
        self.login_button.pack(side="right", padx=(0, 10))
        # 状态牌本身就是「重新检查」：点一下跑 check_auth。原来的「刷新」按钮
        # 和这块状态牌说的是同一件事，两个控件留一个。
        self.auth_badge = ctk.CTkButton(
            topbar, text="尚未检查", width=92, height=32,
            corner_radius=6, fg_color=self.SUNKEN, hover_color=self.ACCENT_TINT,
            border_width=1, border_color="#D5D9DF",
            text_color=self.MUTED, font=_font(12), command=self.check_auth)
        self.auth_badge.pack(side="right", padx=(0, 24))

        # ---- page container ----------------------------------------------
        # Every sidebar entry owns one page frame stacked in page_host. The
        # download workshop's content is built directly into its frame below;
        # the other five are created on demand by _create_page().
        self.pages = {}
        self._current_page = "下载工坊"

        self.page_host = ctk.CTkFrame(main, fg_color=self.BG, corner_radius=0)
        self.page_host.pack(fill="both", expand=True, padx=24, pady=(10, 10))

        # The workshop page scrolls as a whole. On a short window the download
        # card (buttons, credential fields, status row) fell below the bottom
        # edge with no way to reach it -- the user hit exactly that. Everything
        # lives in a scrollable frame; the results list keeps its own inner
        # scroll, and the body gets a fixed height so the outer scrollbar has
        # something concrete to scroll past.
        # ③ 下载面板固定在底部，不跟内容一起滚：它是操作区，任何窗口高度下
        # 都必须可见。以前它和卡片一起放在滚动区里，靠"算卡片区高度"来腾地方，
        # 算错一次（窗口刚建、DPI 变化）底部按钮就被裁掉。
        footer = ctk.CTkFrame(self.page_host, fg_color=self.BG, corner_radius=0)
        footer.pack(side="bottom", fill="x", pady=(10, 0))
        self.workshop_footer = footer
        page_scroll = self._scrollable(
            self.page_host, fg_color=self.BG, corner_radius=0,
            scrollbar_button_color=self.HAIRLINE,
            scrollbar_button_hover_color=self.ACCENT_TINT)
        page_scroll.pack(fill="both", expand=True)
        self.page_scroll = page_scroll
        page = ctk.CTkFrame(page_scroll, fg_color=self.BG, corner_radius=0)
        page.pack(fill="x", expand=True)
        self.pages["下载工坊"] = page_scroll

        head_row = ctk.CTkFrame(page, fg_color="transparent")
        head_row.pack(fill="x")
        self.workshop_head = head_row
        ctk.CTkLabel(head_row, text="下载工坊", text_color=self.INK,
                     font=_font(18, "bold")).pack(side="left")
        self.result_count = ctk.CTkLabel(head_row, text="搜索结果会显示在这里",
                                         text_color=self.FAINT, font=_font(12))
        self.result_count.pack(side="left", padx=(16, 0), pady=(4, 0))

        # ---- main grid: results card + detail card -----------------------
        self.body = ctk.CTkFrame(page, fg_color="transparent")
        # Minimum height, not a fixed one: inside the scrollable page the body
        # must be AT LEAST tall enough to be usable (420 px fits the result and
        # detail cards), but the introduction inside it must still GROW when the
        # window is taller -- grid row weight 0 below stretches it. A hard
        # pack_propagate(False) squeezed the intro to 113 px on a 680 window
        # (5.9 lines, just under the 6-line bar the layout test guards).
        # fill=x, never expand: inside a CTkScrollableFrame the canvas height
        # is fixed, so an expanding child gets the CANVAS height, not its
        # content height -- that is what squeezed the intro to 113 px even
        # after it learned to size itself.
        self.body.pack(fill="x", pady=(10, 0))
        # grid_propagate(False)：不禁用的话 body 的高度由子控件的请求高度决定，
        # configure(height=...) 根本不生效——窗口再高，卡片区也只长到内容那么高，
        # 下半屏一直空着（实测 897 高窗口里剩 130px）。
        self.body.grid_propagate(False)
        self.body.configure(height=420)
        self.body.grid_columnconfigure(0, weight=0)
        self.body.grid_columnconfigure(1, weight=1)
        self.body.grid_rowconfigure(0, weight=1)

        # 内容要不要撑满窗口：窗口高时，固定 420 会在下面留一大片空白（实测
        # 1920x1080 下约 130 px，像页面没加载完）。按窗口高度反算卡片区高度，
        # 420 是下限；窗口矮时仍由外层滚动条接管。
        #
        # 只绑 root 的 <Configure>，并且只认 event.widget 是 root 的那次：
        # 绑在 scrolling frame 上会形成「改高度 -> 重排 -> 又触发 Configure」
        # 的循环，实测直接把解释器打崩（Segmentation fault）。
        def _fit_body_to_window(_event=None):
            head = getattr(self, "workshop_head", None)
            panel = getattr(self, "export_panel", None)
            if head is None or panel is None or getattr(self, "_fitting", False):
                return
            viewport = self.page_host.winfo_height()
            # page_host 在窗口刚建立时可能还没收到最终的几何，报出比可视区更大的
            # 高度；外层滚动视口（canvas）才是真正的可用高度，两者取小。
            canvas = getattr(self.page_scroll, "_parent_canvas", None)
            if canvas is not None:
                try:
                    viewport = min(viewport, canvas.winfo_height())
                except Exception:
                    pass
            if viewport <= 1:
                return
            self._fitting = True
            # 卡片区 = 视口 - 标题行 - ③ 面板 - 两处 13px 间距 - 底部留白。
            # 这些像素是物理像素，而 configure(height=) 吃的是逻辑像素，
            # 125% 缩放下直接相减会大 25%，反而把页面撑出滚动条。
            try:
                scale = ctk.ScalingTracker.get_window_dpi_scaling(self.root) or 1.0
            except Exception:
                scale = 1.0
            # ③ 面板已经在滚动区之外，这里只需扣掉标题行和间距。
            available = (viewport - head.winfo_height() - 24) / scale
            target = int(max(340, available))
            try:
                current = int(self.body.cget("height"))
            except (TypeError, ValueError):
                current = 0
            try:
                if abs(current - target) > 8:
                    self.body.configure(height=target)
                # 状态行会写整段缺失说明（「152 张插图…2537 条划线…」），
                # 没有 wraplength 时标签的请求宽度等于整行文字，会把 ③ 面板
                # 撑出窗口，右侧按钮被推出去。按窗口宽度换行。
                status = getattr(self, "status_label", None)
                if status is not None:
                    status.configure(
                        wraplength=int(max(280,
                                           (self.page_host.winfo_width() / scale) - 56)))
            finally:
                self._fitting = False

        def _on_root_configure(event):
            if event.widget is self.root:
                _fit_body_to_window()
        self.root.bind("<Configure>", _on_root_configure)
        # 可视区大小变化（窗口缩放、滚动条出现/消失）也重算一次。
        canvas = getattr(self.page_scroll, "_parent_canvas", None)
        if canvas is not None:
            canvas.bind("<Configure>", _fit_body_to_window, add="+")

        left = ctk.CTkFrame(self.body, fg_color=self.CARD, corner_radius=self.RADIUS,
                            border_width=1, border_color=self.HAIRLINE, width=380)
        left.grid(row=0, column=0, sticky="nsw", padx=(0, 14))
        left.pack_propagate(False)
        self._section(left, "①", "搜索结果", padx=18, pady=10)
        # 排队入口放在结果卡片里，跟着「勾选」走：勾了几本这里就有几本，
        # 没勾选时是灰的。顶栏不再为它单独占一个按钮。
        queue_row = ctk.CTkFrame(left, fg_color="transparent")
        queue_row.pack(fill="x", padx=18, pady=(4, 2))
        self.queue_row = queue_row
        ctk.CTkLabel(queue_row, text="勾选多本可排队下载", text_color=self.FAINT,
                     font=_font(11)).pack(side="left")
        self.queue_add_button = self._quiet_button(
            queue_row, "加入队列 0 本", 112, self._enqueue_checked)
        self.queue_add_button.configure(height=26, state="disabled")
        self.queue_add_button.pack(side="right")
        # height=120 是"请求高度"不是最终高度（下面 expand 会吃掉剩余空间）。
        # 默认 200 会在矮窗口里把底部的翻页条挤出可视区：pack 先满足先入队的
        # 控件，列表请求太高，后打包的 page_bar 只剩 1x1（测试里实测 4 页结果
        # 时翻页条消失）。
        self.results = _ResultCanvas(left, self)
        self.results.pack(fill="both", expand=True, padx=(10, 6), pady=(0, 4))

        # Results are paged rather than all built at once. Repainting a
        # CTkScrollableFrame is synchronous and its cost grows with the number
        # of child widgets: building one page of 20 costs ~2 s of blocked main
        # thread, and a second search adds ~1 s destroying the old cards --
        # together enough for Windows to declare the window unresponsive.
        self.page_bar = ctk.CTkFrame(left, fg_color="transparent")
        # after=self.queue_row：pack 按打包顺序分空间，翻页条要排在会 expand
        # 的结果列表之前，否则列表的请求高度会把底部条挤成 1x1（4 页结果时
        # 翻页条直接消失）。不能写 before=self.results——CTkScrollableFrame
        # 的 pack 转给了内部 canvas，Tk 认为它没被 packed。
        self.page_bar.pack(side="bottom", fill="x", padx=18, pady=(0, 10),
                            after=self.queue_row)
        self.prev_button = self._quiet_button(
            self.page_bar, "上一页", 84, lambda: self._turn_page(-1))
        self.prev_button.pack(side="left")
        self.page_label = ctk.CTkLabel(
            self.page_bar, text="", text_color=self.MUTED, font=_font(12))
        self.page_label.pack(side="left", padx=12)
        self.next_button = self._quiet_button(
            self.page_bar, "下一页", 84, lambda: self._turn_page(1))
        self.next_button.pack(side="left")
        self._set_page_buttons(0, 0)

        right = ctk.CTkFrame(self.body, fg_color=self.CARD, corner_radius=self.RADIUS,
                             border_width=1, border_color=self.HAIRLINE)
        right.grid(row=0, column=1, sticky="nsew")

        self._section(right, "②", "确认书籍", padx=20, pady=10)
        info_row = ctk.CTkFrame(right, fg_color=self.CARD)
        info_row.pack(fill="x", padx=20, pady=(2, 0))
        self.cover = ctk.CTkLabel(info_row, text="封面",
                                  width=self.DETAIL_COVER_W, height=self.DETAIL_COVER_H,
                                  fg_color=self.SUNKEN, corner_radius=6,
                                  text_color=self.FAINT, font=_font(12))
        self.cover.pack(side="left", anchor="n", padx=(0, 16))
        meta = ctk.CTkFrame(info_row, fg_color=self.CARD)
        meta.pack(side="left", fill="both", expand=True)
        # CTkLabel defaults to height=28, so every label here claimed 35 px even
        # while empty. Asking for height=1 lets each one shrink to its text,
        # which is what hands the space to the introduction.
        self.book_title_label = ctk.CTkLabel(
            meta, text="先从左侧搜索并点击一本书", text_color=self.INK, height=1,
            font=_font(18, "bold"), justify="left", anchor="w", wraplength=540)
        self.book_title_label.pack(fill="x", anchor="w", pady=(0, 4))
        # Author and category share a line, rating and id share the next one:
        # the introduction needs the height more than a five-line metadata
        # block does.
        self.author_label = ctk.CTkLabel(meta, text="", text_color=self.MUTED, height=1,
                                         font=_font(12), anchor="w", wraplength=540)
        self.author_label.pack(fill="x", pady=(0, 2))
        self.category_label = ctk.CTkLabel(meta, text="", text_color=self.MUTED, height=1,
                                           font=_font(12), anchor="w", wraplength=540)
        self.category_label.pack(fill="x", pady=(0, 2))
        self.rating_label = ctk.CTkLabel(meta, text="", text_color=self.AMBER, height=1,
                                         font=_font(12), anchor="w")
        self.rating_label.pack(fill="x", pady=2)
        self.id_label = ctk.CTkLabel(meta, text="", text_color=self.FAINT, height=1,
                                     font=_font(11, "normal", MONO), anchor="w")
        self.id_label.pack(fill="x", pady=(1, 0))

        # 写死的 wraplength 在 125% 缩放下会比列本身还宽（540 * 1.25 = 675，
        # 实际列宽约 555），「分类 · 出版社」那行于是被右边缘截断——实测显示成
        # 「出版社: 中信出版集团 · 出」。按实际列宽重新设，窗口拉宽拉窄都跟着变。
        def _fit_meta_wrap(event):
            # CTkLabel multiplies wraplength by the window scaling, so a physical
            # pixel width would come out 25% too wide and clip again.
            try:
                scale = ctk.ScalingTracker.get_window_dpi_scaling(self.root) or 1.0
            except Exception:
                scale = 1.0
            width = int(max(200, (event.width - 8) / scale))
            for label in (self.book_title_label, self.author_label, self.category_label):
                label.configure(wraplength=width)
        meta.bind("<Configure>", _fit_meta_wrap)

        ctk.CTkFrame(right, height=1, fg_color=self.HAIRLINE_SOFT).pack(fill="x", padx=20, pady=(9, 0))
        ctk.CTkLabel(right, text="简介", text_color=self.FAINT, height=1,
                     font=_font(12)).pack(anchor="w", padx=20, pady=(6, 2))
        # The introduction is the one part of this column worth real estate, so
        # it expands into whatever the fixed rows leave over. The requested
        # height is deliberately small: pack hands the slack to an expanding
        # child, but if the request alone were larger than the leftover the
        # rows below would be squeezed to nothing.
        self.intro = ctk.CTkTextbox(
            right, height=90, fg_color=self.SUNKEN, corner_radius=8,
            border_width=1, border_color=self.HAIRLINE,
            wrap="word", text_color=self.MUTED, font=_font(13))
        self.intro.pack(fill="x", padx=20, pady=(0, 0))
        self.intro.insert("1.0", "点击左侧搜索结果后，这里会显示简介和书籍详情。")
        self.intro.configure(state="disabled")

        # ---- III download: its own card, as in the reference design ------
        # The right column keeps book identity + intro; the action zone moves
        # below both columns so it spans the full width, exactly like the
        # reference's bottom "③ 下载到电脑" panel.
        export = ctk.CTkFrame(self.workshop_footer, fg_color=self.CARD,
                              corner_radius=self.RADIUS,
                              border_width=1, border_color=self.HAIRLINE)
        export.pack(fill="x")
        self.export_panel = export
        # ③ 面板的高度在运行中会变（状态文字换行、按钮行出现），只在窗口
        # Configure 时算一次，面板一变高就把底部按钮挤出可视区。
        export.bind("<Configure>", _fit_body_to_window)
        export.grid_columnconfigure(0, weight=0)
        self._section(export, "③", "下载到电脑",
                      grid_at={"row": 0, "column": 0, "columnspan": 1, "sticky": "w",
                               "padx": 18, "pady": (8, 0)})
        # 下拉框原来没有标签，用户会把「注释和想法」当成筛选/视图；四个档位的
        # 差别只写在代码注释里，默认档会在书末追加几十页附录也不告诉人。
        ctk.CTkLabel(export, text="标注方式", text_color=self.FAINT,
                     font=_font(12)).grid(row=0, column=1, sticky="e",
                                          padx=(0, 6), pady=(12, 0))
        # 提示文字是这个行里唯一可伸缩的东西，给它一个宽度上限让它换行：CI 的
        # runner 窄（1024），整行固定宽度会把「译文」下拉挤出卡片右边缘（实测
        # 1120 宽 100% 缩放差 12px、1000 宽差 57px）。封顶后挤的是它自己。
        self.annotations_hint = ctk.CTkLabel(export, text="", text_color=self.FAINT,
                                             font=_font(11), anchor="w",
                                             wraplength=132, justify="left")
        self.annotations_hint.grid(row=0, column=3, sticky="w", padx=(10, 12),
                                   pady=(12, 0))
        # 并发选择器去掉了：实测把 jobs 提到 2 以上更容易触发 426 限流，而队列本身
        # 是串行的（per-book 锁互不冲突），单本下载也没有并发收益。worker 固定按
        # jobs=1 启动，见 _queue_args()。
        # 标注有四档，不是两个开关：注释和想法（两样都进书末附录）/ 注释 / 想法 /
        # 纯正文。用一张模块级表派生选项、默认值和 worker 参数——三处各写一份字面量
        # 漂移过，就是 W3 那次下载按钮崩溃的成因。
        # issue #98：用户上次选的档位在启动时恢复，改动即写回 ui-prefs.json。
        # 三个键都先在 _prefs 里读；值非法时 _annotation_mode/_translation_mode
        # 自带回退，不合法的标签不会让导出崩（W3 的教训）。
        saved_annotation = self._prefs.get("annotation_mode")
        if saved_annotation not in tuple(mode.label for mode in _ANNOTATION_MODES):
            saved_annotation = _DEFAULT_ANNOTATION_MODE.label
        self.annotations_var = ctk.StringVar(value=saved_annotation)
        self.annotations_box = ctk.CTkComboBox(
            export, values=tuple(mode.label for mode in _ANNOTATION_MODES),
            variable=self.annotations_var, width=104, height=28, state="readonly",
            # 与原来「并发」框同一套质感：圆角、卡片底色、下拉列表也用卡片色，
            # 按钮区沿用顶栏的细线色。不设 border_width——CTkComboBox 默认无边框，
            # 加了反而比原来的并发框多一圈描边。
            corner_radius=6, fg_color=self.CARD, border_color="#D5D9DF",
            text_color=self.INK, font=_font(12), dropdown_font=_font(12),
            dropdown_fg_color=self.CARD, dropdown_text_color=self.INK,
            button_color=self.HAIRLINE, button_hover_color=self.SUNKEN)
        self.annotations_box.grid(row=0, column=2, sticky="e", padx=(0, 0), pady=(12, 0))
        self.annotations_hint.configure(
            text=_ANNOTATION_HINTS.get(self.annotations_var.get(), ""))
        self.annotations_var.trace_add(
            "write", lambda *_a: (
                self.annotations_hint.configure(
                    text=_ANNOTATION_HINTS.get(self.annotations_var.get(), "")),
                self._save_export_pref("annotation_mode", self.annotations_var.get())))
        self._make_combo_keyboard_reachable(self.annotations_box)
        # 这里以前是 configure(state="disabled")，而全文件只有 _handle_done() 会把它
        # 恢复成 readonly——也就是首次下载之前用户根本改不了标注模式，只能用它硬编码
        # 的默认值。既然默认值现在换成了「注释和想法」，这一格必须开机就可选。
        self.annotations_box.configure(state="readonly")
        # 译文与标注方式并列，放在同一个操作区：选书之后当场决定要不要译文，不用
        # 跑去设置页。三个档位的名字本身已经说明了后果，这一格不再配提示文字，
        # 完整解释留在设置页（那里只说明，不再放第二个控件）。
        ctk.CTkLabel(export, text="译文", text_color=self.FAINT,
                     font=_font(12)).grid(row=0, column=4, sticky="e",
                                          padx=(14, 6), pady=(12, 0))
        saved_translation = self._prefs.get("translation_mode")
        if saved_translation not in tuple(option[0] for option in _TRANSLATION_MODES):
            saved_translation = _DEFAULT_TRANSLATION[0]
        self.translation_var = ctk.StringVar(value=saved_translation)
        self.translation_box = ctk.CTkComboBox(
            export, values=tuple(label for label, _value, _hint in _TRANSLATION_MODES),
            variable=self.translation_var, width=96, height=28, state="readonly",
            corner_radius=6, fg_color=self.CARD, border_color="#D5D9DF",
            text_color=self.INK, font=_font(12), dropdown_font=_font(12),
            dropdown_fg_color=self.CARD, dropdown_text_color=self.INK,
            button_color=self.HAIRLINE, button_hover_color=self.SUNKEN)
        self.translation_box.grid(row=0, column=5, sticky="e", padx=(0, 12), pady=(12, 0))
        self._make_combo_keyboard_reachable(self.translation_box)
        self.translation_var.trace_add(
            "write", lambda *_a: self._save_export_pref(
                "translation_mode", self.translation_var.get()))
        # 划线画不画进正文，与标注方式正交（issue #93：有人只要注释、不要高亮）。
        # 想法数据寄生在划线接口返回的 range 上，所以关掉勾选仍会取数据、想法
        # 角标照常落位，只是正文里不再画高亮——这层语义进 README 和确认框，
        # 控件旁只留名字。
        self.underline_var = tk.BooleanVar(value=bool(self._prefs.get("underline_marks", True)))
        self.underline_check = ctk.CTkCheckBox(
            export, text="划线", variable=self.underline_var, height=28,
            corner_radius=6, border_width=1, border_color="#D5D9DF",
            fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
            text_color=self.INK, font=_font(12))
        self.underline_check.grid(row=0, column=6, sticky="e", padx=(10, 18),
                                  pady=(12, 0))
        self.underline_var.trace_add(
            "write", lambda *_a: self._save_export_pref(
                "underline_marks", bool(self.underline_var.get())))
        self.probe_button = ctk.CTkButton(
            export, text="先检查第一章", command=self.probe, height=36,
            corner_radius=6, fg_color=self.CARD, hover_color=self.SUNKEN,
            border_width=1, border_color="#D5D9DF",
            text_color=self.MUTED, font=_font(13))
        self.probe_button.grid(row=1, column=0, padx=(18, 6), pady=(6, 10), sticky="ew")
        self.export_button = ctk.CTkButton(
            export, text="开始下载 / 继续下载", height=36, command=self.export,
            corner_radius=6, fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
            text_color="#FFFFFF", font=_font(13))
        self.export_button.grid(row=1, column=1, columnspan=3, padx=(6, 18),
                                pady=(6, 10), sticky="ew")

        # --- credentials, inline ------------------------------------------------
        # No dialog, no second window: when the credentials are incomplete this
        # panel takes the place of the buttons and says what is missing. It
        # hides itself again the moment load_credentials() would succeed, so the
        # window is the only UI a new user ever has to look at.
        # Credential fields scroll with workshop content, never consume the
        # fixed action area or the viewport of unrelated pages.
        self.creds_panel = ctk.CTkFrame(page, fg_color=self.SUNKEN,
                                         corner_radius=8)

        ctk.CTkLabel(self.creds_panel, text="需要两个凭证才能下载",
                     text_color=self.INK, anchor="w",
                     font=_font(14, "bold")).pack(fill="x", padx=18, pady=(14, 4))

        self.creds_hint = ctk.CTkLabel(
            self.creds_panel, text="", text_color=self.FAINT, anchor="w",
            font=_font(12), wraplength=560, justify="left")
        self.creds_hint.pack(fill="x", padx=18)

        # wr_skey only: the QR login fills it, so a field is the wrong control.
        self.scan_only_frame = ctk.CTkFrame(self.creds_panel, fg_color="transparent")
        ctk.CTkLabel(self.scan_only_frame,
                     text="wr_skey 由「扫码登录」自动获取，无需手动填写。",
                     text_color=self.FAINT, anchor="w", font=_font(12),
                     wraplength=520, justify="left").pack(fill="x", pady=(10, 6))
        self.scan_now_button = ctk.CTkButton(
            self.scan_only_frame, text="去扫码登录", height=34, command=self.open_login,
            corner_radius=6, fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
            text_color="#FFFFFF", font=_font(13))
        self.scan_now_button.pack(anchor="w")

        # Both fields: first run, or a credential file that cannot be read.
        self.fields_frame = ctk.CTkFrame(self.creds_panel, fg_color="transparent")
        ctk.CTkLabel(self.fields_frame, text="API Key（以 wrk- 开头）",
                     text_color=self.INK, anchor="w",
                     font=_font(12)).pack(fill="x", pady=(12, 0))
        ctk.CTkLabel(self.fields_frame,
                     text="在 weread.qq.com/r/weread-skills 登录后复制。不需要开开发者模式。",
                     text_color=self.FAINT, anchor="w", font=_font(11)
                     ).pack(fill="x", pady=(0, 4))
        self.creds_api_entry = ctk.CTkEntry(self.fields_frame, width=520, height=34,
                                            placeholder_text="wrk-xxxxxxxxxxxx")
        self.creds_api_entry.pack(fill="x")
        ctk.CTkLabel(self.fields_frame, text="wr_skey",
                     text_color=self.INK, anchor="w",
                     font=_font(12)).pack(fill="x", pady=(10, 0))
        ctk.CTkLabel(self.fields_frame,
                     text="扫码登录后自动填入；只有扫码失败时才需要手动粘贴。",
                     text_color=self.FAINT, anchor="w", font=_font(11)
                     ).pack(fill="x", pady=(0, 4))
        self.creds_skey_entry = ctk.CTkEntry(self.fields_frame, width=520, height=34)
        self.creds_skey_entry.pack(fill="x")
        creds_buttons = ctk.CTkFrame(self.fields_frame, fg_color="transparent")
        creds_buttons.pack(fill="x", pady=(12, 6))
        ctk.CTkButton(creds_buttons, text="保存", width=96, height=32,
                      command=self._save_creds_inline,
                      corner_radius=6, fg_color=self.ACCENT,
                      hover_color=self.ACCENT_HOVER, text_color="#FFFFFF",
                      font=_font(13)).pack(side="left")
        ctk.CTkButton(creds_buttons, text="打开 skills 页面", width=140, height=32,
                      command=lambda: __import__("webbrowser").open(SKILLS_URL),
                      corner_radius=6, fg_color=self.CARD, hover_color=self.SUNKEN,
                      border_width=1, border_color="#D5D9DF",
                      text_color=self.MUTED, font=_font(13)).pack(side="left",
                                                                 padx=(10, 0))
        self.creds_error = ctk.CTkLabel(self.fields_frame, text="", anchor="w",
                                        text_color=self.RED, font=_font(12),
                                        wraplength=520, justify="left")
        self.creds_error.pack(fill="x", pady=(4, 10))
        self.creds_api_entry.bind("<Return>", lambda _e: self.creds_skey_entry.focus_set())
        self.creds_skey_entry.bind("<Return>", lambda _e: self._save_creds_inline())

        # progress + status live on the same card, below the buttons
        self.progress = ctk.CTkProgressBar(
            export, height=6, corner_radius=3, progress_color=self.ACCENT,
            fg_color=self.HAIRLINE_SOFT)
        self.progress.grid(row=2, column=0, columnspan=4, sticky="ew",
                           padx=18, pady=(0, 6))
        self.progress.set(0)
        self.status_label = ctk.CTkLabel(
            export, textvariable=self.status, text_color=self.MUTED, height=1,
            font=_font(12), justify="left", anchor="w", wraplength=960)
        self.status_label.grid(row=3, column=0, columnspan=4, sticky="w",
                               padx=18, pady=(0, 6))

        task_row = ctk.CTkFrame(export, fg_color="transparent")
        task_row.grid(row=4, column=0, columnspan=4, sticky="ew", padx=18, pady=(0, 10))
        self.pause_button = ctk.CTkButton(
            task_row, text="暂停下载", width=104, height=32, corner_radius=6,
            fg_color=self.RED_TINT, hover_color="#F6DEDE", text_color=self.RED,
            font=_font(12), command=self._on_pause_click, state="disabled")
        self.pause_button.pack(side="left")
        self.retry_button = self._quiet_button(task_row, "重试", 64, self._retry_last)
        self.open_button = self._quiet_button(task_row, "打开下载目录", 128, self.open_output)
        self.open_button.pack(side="right")
        self.log_button = self._quiet_button(task_row, "查看技术日志", 118, self.open_logs)
        self.log_button.pack(side="right", padx=8)
        self.logout_button = self._quiet_button(
            task_row, "退出登录", 92, self.logout)
        self.logout_button.pack(side="right", padx=(0, 8))
        self.logout_button.configure(state="disabled")
        # No log panel in the window: it duplicated the "查看技术日志" button
        # and cost the space the book introduction actually needs. Worker lines
        # still go to the log file via _log()/_persist_log().
        #
        # 首帧之后补一次卡片区高度：Configure 只在窗口尺寸变化时来，启动时
        # 窗口已经定好尺寸，不补这一次就仍是 420 的默认值、下半屏照样空着。
        # 用 after(250) 而不是 after_idle：idle 会和首次布局抢同一次 update，
        # 在测试里会把翻页条这类控件的映射推迟一轮。
        self.root.after(250, _fit_body_to_window)

    @staticmethod
    def _make_combo_keyboard_reachable(box):
        """Let the 并发 box be driven from the keyboard, not just the arrow.

        CTkComboBox binds its own click handling to the "dropdown_arrow" /
        "right_parts" canvas tags, which is what opens the list, and that part
        works. What it never does is move keyboard focus to the inner ttk
        combobox, so after opening the list the arrow keys still did nothing.

        So this only takes focus; it deliberately does not open the dropdown
        itself. Opening it here would fire a second, competing open on every
        arrow click and would grab the pointer from a control that already
        handles its own clicks. Guarded because it reaches into customtkinter
        internals: a different layout must keep the stock behaviour, not raise.
        """
        canvas = getattr(box, "_canvas", None)
        if canvas is None:
            return

        def _take_focus(_event=None):
            try:
                # Canvas class bindings may take focus after this widget callback.
                box.after_idle(box.focus_set)
            except Exception:
                pass

        try:
            canvas.bind("<Button-1>", _take_focus, add="+")
        except Exception:
            pass

    def _handle_callback_exception(self, exc_type, exc_value, exc_traceback):
        """Must never raise: an exception escaping a Tk callback closes the app."""
        try:
            details = "".join(traceback.format_exception(exc_type, exc_value, exc_traceback))
            self._persist_log("[UI_CALLBACK_ERROR] " + redact_secrets(details))
        except Exception:
            try:
                self._persist_log("[UI_CALLBACK_ERROR] <详情无法写出>")
            except Exception:
                pass
        try:
            self.status.set("界面操作遇到问题，程序仍在运行。请重试；详细信息已写入技术日志。")
        except Exception:
            pass

    def _persist_log(self, text: str) -> None:
        # 写盘走后台线程（_LogWriter）：这条路径在 Tk 线程上，逐行 open/write
        # 曾被磁盘/杀软卡住主线程 18 秒。入队是微秒级；测试需要确定性时先 flush。
        try:
            _LOG_WRITER.write(self.selected_id or "general",
                              redact_secrets(text) + "\n")
        except Exception:
            pass

    def _log(self, text: str) -> None:
        """Persist one worker line to the log file.

        There is no log panel in the window any more, so this no longer has to
        batch widget updates: the file is the single sink, and "查看技术日志"
        opens it. The buffer is kept only so a burst of worker output cannot
        make the write-per-line cost visible in one tick.
        """
        self._persist_log(text)
        self._log_buffer.append(redact_secrets(text))

    def _flush_log_panel(self) -> None:
        """Drop the buffered lines once per tick.

        The panel they used to feed is gone; the text is already in the log
        file. Clearing here keeps a burst of worker output from growing the
        buffer without bound between ticks.
        """
        self._log_buffer.clear()

    def _is_busy(self) -> bool:
        # A spawn in flight counts as busy: the user cannot start a second
        # worker while the first is still being created off-thread.
        if self._spawn_pending:
            return True
        if self._service_job is not None:
            return True
        return self.process is not None and self.process.poll() is None

    def _start_worker(self, args: list[str], action: str, status: str) -> bool:
        if self._is_busy():
            self.status.set("当前还有一个任务在运行，请等它结束再操作。")
            return False
        request = service_request_for(action, args)
        if request is not None:
            return self._start_service_job(request, args, action, status)
        return self._spawn_worker(args, action, status)

    def _start_service_job(self, request, args: list[str], action: str, status: str) -> bool:
        """Fast path: one warm worker answers read-only commands.

        A cold worker costs ~1 s (LuaJIT + plugin tree); keeping one alive makes
        search / details / auth feel instant. If the service cannot serve the
        request we fall back to the old spawn-on-demand path.
        """
        self._spawn_pending = True
        self.current_action = action
        self.status.set(status)
        self._spawn_started = time.perf_counter()
        job = self._begin_job(action)
        self._service_job = job
        command, arguments = request

        def run():
            started = time.perf_counter()
            code = self._service.request(job, command, arguments, self._service_line)
            if code is None:
                self.events.put(("service-miss", (args, action, status)))
                return
            if code >= 0:
                elapsed = (time.perf_counter() - started) * 1000.0
                if elapsed > 800:
                    self._persist_log("[SERVICE] %s took %.0f ms" % (action, elapsed))
            self.events.put(("done", (job, code)))

        threading.Thread(target=run, daemon=True).start()
        return True

    def _service_line(self, line: str) -> None:
        self.events.put(("line", line))

    def _on_service_miss(self, args, action: str, status: str) -> None:
        self._spawn_pending = False
        self._service_job = None
        self._persist_log("[SERVICE] unavailable for %s; falling back to a fresh worker"
                          % action)
        self._spawn_worker(args, action, status)

    def _spawn_worker(self, args: list[str], action: str, status: str) -> bool:
        command = worker_command(args)
        if command is None:
            self._log(f"下载组件未找到：{WORKER_NAME}")
            self._ask("showerror", 
                "缺少下载组件",
                f"没有找到 {WORKER_NAME}。\n\n请确认程序目录完整（WeReadDesktop 与 WeReadWorker "
                "两个文件夹都在同一层），或重新解压一次程序。")
            return False
        env = os.environ.copy()
        env["PYTHONIOENCODING"] = "utf-8"
        # The Popen itself runs OFF the Tk thread. MEASURED 2026-10-12: doing it
        # on the Tk thread inside a button callback froze the window for 23-26 s
        # ([SPAWN] ... the window was blocked for that long, five [STALL_STACK]
        # samples all sitting in subprocess._execute_child), because Windows
        # Defender scans a freshly deployed 13 MB exe plus a 3211-file plugin
        # tree before letting the first launch through. Everything below that
        # can block is state the user can see; the actual spawn cannot.
        #
        # While the spawn is in flight the app counts as busy, so a second
        # click cannot race a second process. The widgets flip when the process
        # actually exists, via the same event queue every worker line uses.
        self._spawn_pending = True
        self.current_action = action
        self.status.set(status)
        self._spawn_started = time.perf_counter()

        def spawn():
            spawn_started = time.perf_counter()
            try:
                process = subprocess.Popen(
                    command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                    text=True, encoding="utf-8", errors="replace", bufsize=1, env=env,
                    cwd=str(Path(command[0]).parent),
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            except OSError as exc:
                self.events.put(("spawn-failed", (action, f"{type(exc).__name__}: {exc}")))
                return
            spawn_ms = (time.perf_counter() - spawn_started) * 1000.0
            # 记下进程刚建好的时刻：子进程真正开始输出还要多久，决定了用户
            # 感知到的"点了没反应"到底出在 CreateProcess 还是引擎启动上。
            self._spawn_at = time.perf_counter()
            self._spawn_action = action
            if spawn_ms > 500:
                self._persist_log(
                    "[SPAWN] worker %s took %.0f ms to start (spawned off the Tk "
                    "thread; the window was never blocked)" % (action, spawn_ms))
            self.events.put(("spawned", (action, process)))

        self.pause_button.configure(state="normal" if action == "export" else "disabled")
        threading.Thread(target=spawn, daemon=True).start()
        return True

    def _begin_job(self, action: str) -> int:
        """Enter the busy state for one job and return its sequence number.

        Shared by the spawn path and the warm-service path so both reset exactly
        the same widgets: a service request must look like any other job to the
        rest of the window.
        """
        self._spawn_pending = False
        self.last_failure_status = None
        try:
            self.retry_button.pack_forget()
        except Exception:
            pass
        self.job_seq += 1
        job = self.job_seq
        self.last_failure = False
        # A running worker already carries its own annotation decision, so
        # changing it now would silently not apply to this job.
        self.annotations_box.configure(state="disabled")
        self._set_busy_controls(True)
        self.last_unresolved = False
        self.omissions = None
        self.pause_button.configure(state="normal" if action == "export" else "disabled")
        return job

    def _handle_spawned(self, action: str, process) -> None:
        """Adopt a worker started off the Tk thread; runs on the Tk thread."""
        if not self._spawn_pending:
            # A newer action superseded this spawn; kill the orphan.
            try:
                process.kill()
            except Exception:
                pass
            return
        self.process = process
        job = self._begin_job(action)
        if action == "export" and self._pause_requested:
            try:
                process.terminate()
            except OSError as exc:
                self._persist_log("[PAUSE_ERROR] %s" % type(exc).__name__)
        self.reader = threading.Thread(target=self._read_output, args=(self.process, job), daemon=True)
        self.reader.start()

    def _handle_spawn_failed(self, action: str, detail: str) -> None:
        """The off-thread Popen raised; tell the user and unstick the widgets."""
        self._spawn_pending = False
        self.current_action = ""
        self._pause_requested = False
        # 没有 worker 在跑，标注格不该停在 disabled——否则一次启动失败之后，
        # 用户再也改不了模式（全文件只有 _handle_done 会恢复它）。
        self.annotations_box.configure(state="readonly")
        self._set_busy_controls(False)
        self._persist_log(f"[WORKER_START_ERROR] {detail}")
        self.status.set("任务没有启动。请查看技术日志后重试。")
        if action == "export" and self.queue_running:
            self._pause_queue()
            self.status.set("任务没有启动，队列已暂停；点击“继续队列”重试当前书。")
        if action == "shelf":
            self._show_shelf_error()

    def _read_output(self, process, job: int):
        try:
            if process.stdout is not None:
                first = True
                for line in process.stdout:
                    if first:
                        first = False
                        at = getattr(self, "_spawn_at", None)
                        if at is not None:
                            self._persist_log(
                                "[SPAWN] worker %s first output after %.0f ms"
                                % (getattr(self, "_spawn_action", "?"),
                                   (time.perf_counter() - at) * 1000.0))
                    self.events.put(("line", line.rstrip("\r\n")))
        finally:
            try:
                code = process.wait()
            except Exception:
                code = -1
            self.events.put(("done", (job, code)))

    def _poll(self):
        # The refresh loop must survive anything the worker sends, otherwise the
        # window looks dead (or closes) after a failed search / detail request.
        #
        # Stall watchdog: Windows calls a window "not responding" when its
        # message pump goes unpumped for about five seconds, so the useful
        # number is the gap between the end of one tick and the start of the
        # next. Four separate causes were ruled out by measurement, so this
        # records the real one to the log file instead of guessing again.
        now = time.perf_counter()
        gap_ms = (now - self._last_tick_end) * 1000.0
        self._last_tick_end = now
        self._poll_ticks += 1
        startup_ticks = self._poll_ticks <= 2
        started = now
        try:
            self._drain_events()
        except Exception:
            self._handle_callback_exception(*sys.exc_info())
        finally:
            blocked_ms = (time.perf_counter() - started) * 1000.0
            if self._consume_resume():
                # The machine suspended us. The gap is wall time the Tk loop
                # never got a chance to run for, not a blocked thread.
                self._note_resume(gap_ms)
            elif self._modal_depth > 0:
                # A modal dialog holds the main loop on purpose until it is
                # answered, so that time is the user's, not a defect. Logging it
                # as a stall buried the real ones: a dialog left open for 87 s
                # produced an entry indistinguishable from a frozen thread.
                if not startup_ticks and (gap_ms > STALL_LOG_MS or blocked_ms > STALL_LOG_MS):
                    self._persist_log(
                        "[STALL-MODAL] %s gap=%.0fms blocked=%.0fms action=%s "
                        "(a dialog is waiting for an answer)"
                        % (time.strftime("%H:%M:%S"), gap_ms, blocked_ms,
                           self.current_action or "-"))
            elif not startup_ticks and (gap_ms > STALL_LOG_MS or blocked_ms > STALL_LOG_MS):
                # Timestamped, because a stall has to be correlated with the
                # sampler's own output to be worth anything.
                self._persist_log(
                    "[STALL] %s gap=%.0fms blocked=%.0fms action=%s queue=%d"
                    % (time.strftime("%H:%M:%S"), gap_ms, blocked_ms,
                       self.current_action or "-", self.events.qsize()))
            try:
                self.root.after(100, self._poll)
            except Exception:
                pass

    def _consume_resume(self):
        """True once if the sampler saw the process get suspended since last tick.

        The sampler asks for time.sleep(0.2) and measures what it really got. A
        machine that suspends makes that return tens of seconds late; a thread
        that is merely wedged anywhere in the process does not, because the
        sampler keeps running. That is what separates "the OS took the CPU away"
        from "the Tk thread is stuck", which the wall clock cannot tell apart.
        The mark is only ever set on a real overrun, so it is consumed as-is.
        """
        if not self._resume_mark:
            return False
        self._resume_mark = 0.0
        return True

    def _note_resume(self, gap_ms):
        """Record a sleep as one, and repaint, because that is the real need.

        Windows marks a window "(未响应)" from the message pump going quiet, and a
        machine that suspends for a minute stops the pump without the app being at
        fault. The window also comes back holding whatever was on screen before
        the suspend, so the redraw is what the user actually needs.
        """
        self._persist_log(
            "[RESUME] %s gap=%.0fms action=%s "
            "(the OS suspended this process; the Tk loop was not blocked)"
            % (time.strftime("%H:%M:%S"), gap_ms, self.current_action or "-"))
        try:
            self.root.after(0, self._redraw_after_resume)
        except Exception:
            pass

    def _redraw_after_resume(self):
        try:
            self.root.update_idletasks()
            self._flush_log_panel()
        except Exception:
            self._handle_callback_exception(*sys.exc_info())

    def _stop_stall_watch(self, event):
        if event.widget is self.root:
            self._stall_stop.set()
            # Release the watcher's Tk references while the UI thread still owns them.
            self._stall_watcher.join(timeout=1)
            for callback in self.root.tk.call("after", "info"):
                self.root.after_cancel(callback)

    def _watch_for_stalls(self):
        """Sample the Tk thread while it is stuck, because _poll cannot.

        A stall is only visible after it ends, so logging the stack from _poll
        would just record _poll. This thread is independent of the main loop and
        polls the main thread's frames, so it captures where the Tk thread was
        actually sitting during the freeze. Every candidate reached from the
        callbacks has already been measured and is fast (widget build 153 ms,
        worker start 0.7 s, Popen 13 ms), and guessing produced four wrong
        answers, so the next occurrence is recorded rather than inferred.
        """
        main_id = threading.main_thread().ident
        reported = 0.0
        while True:
            # Measure the sleep instead of trusting the argument: this thread is
            # not blocked by whatever wedges the Tk thread, so a sleep that comes
            # back far later than it was asked for means the OS suspended the
            # whole process, not that the app is stuck.
            asked = time.perf_counter()
            if self._stall_stop.wait(0.2):
                return
            overran_ms = (time.perf_counter() - asked - 0.2) * 1000.0
            if overran_ms > RESUME_MIN_MS:
                # Only mark it; the next tick reports it once, with the gap.
                self._resume_mark = time.perf_counter()
                continue
            if self._modal_depth > 0:
                # A dialog is up and the main loop is inside its nested loop on
                # purpose; the stack would only show messagebox internals.
                continue
            last_end = self._last_tick_end
            now = time.perf_counter()
            if now - last_end < 2.0:
                continue
            if now - reported < 5.0:
                continue  # one report per stall, not one per sample
            reported = now
            stack = self._stack_of(main_id)
            self._persist_log(
                "[STALL_STACK] %s stuck %.0fms action=%s\n    %s"
                % (time.strftime("%H:%M:%S"),
                   (now - last_end) * 1000.0,
                   self.current_action or "-", stack))

    def _stack_of(self, thread_id) -> str:
        try:
            frame = sys._current_frames().get(thread_id)
            if frame is None:
                return "<no frame for thread %s>" % thread_id
            lines = []
            while frame is not None and len(lines) < 12:
                lines.append("%s:%d in %s" % (os.path.basename(frame.f_code.co_filename),
                                              frame.f_lineno, frame.f_code.co_name))
                frame = frame.f_back
            return " <- ".join(lines)
        except Exception as exc:
            return "<stack unavailable: %s>" % type(exc).__name__

    def _drain_events(self):
        try:
            for _ in range(MAX_EVENTS_PER_TICK):
                try:
                    kind, value = self.events.get_nowait()
                except queue.Empty:
                    break
                if kind == "cover":
                    self._apply_detail_cover(value)
                elif kind == "cover-error":
                    self.cover.configure(text="封面暂不可用", image=None)
                elif kind == "card-cover":
                    self._apply_card_cover(*value)
                elif kind == "shelf-cover":
                    self._apply_shelf_cover(*value)
                elif kind == "login":
                    self._handle_login_event(*value)
                elif kind == "spawned":
                    self._handle_spawned(*value)
                elif kind == "spawn-failed":
                    self._handle_spawn_failed(*value)
                elif kind == "service-miss":
                    self._on_service_miss(*value)
                elif kind == "done":
                    self._handle_done(*value)
                elif kind == "update-failed":
                    self._on_update_failed(*value)
                elif kind == "update":
                    self._handle_update(*value)
                else:
                    self._handle_line(value)
        finally:
            # One widget update per tick rather than four per line.
            self._flush_log_panel()

    def _apply_detail_cover(self, image):
        try:
            photo = ctk.CTkImage(light_image=image, dark_image=image,
                                 size=(self.DETAIL_COVER_W, self.DETAIL_COVER_H))
            self._image_refs.append(photo)
            self.cover_image = photo
            self.cover.configure(text="", image=photo)
        except Exception:
            self.cover.configure(text="暂无封面", image=None)

    def _apply_card_cover(self, book_id: str, image):
        widget = self.card_widgets.get(book_id)
        if widget is None:
            return
        label = widget.get("cover")
        if label is None:
            return
        if image is None:
            self.results.set_cover(book_id, None)
            widget["image"] = None
            return
        try:
            # 画布自己按缩放后的槽位裁图（issue #94）：这里只转发解码原图，
            # 缩放系数变了重绘时画布会重新裁，不会拿 1x 小图凑。
            self.results.set_cover(book_id, image)
            widget["image"] = image
        except Exception:
            self.results.set_cover(book_id, None)

    def _parse_shelf(self, value: str):
        """`SHELF\\t{json}` -> list of book dicts, or None when unusable."""
        payload = value.split("\t", 1)[1].strip() if "\t" in value else ""
        if not payload:
            return []
        try:
            rows = json.loads(payload)
        except (ValueError, TypeError):
            return None
        return rows if isinstance(rows, list) else None

    def _apply_shelf_cover(self, book_id, image):
        """Put a fetched cover onto a shelf row; failures keep the placeholder.

        画布自己按缩放后的槽位裁图（issue #94），这里只转发解码原图。
        """
        if image is None:
            return
        try:
            self.shelf_frame.set_cover(book_id, image)
        except Exception:
            pass

    def _handle_line(self, value: str):
        # 运行记录面板：先翻成大白话再追加（issue #99）。原始技术行照旧落盘，
        # 两者互不影响；这是唯一的追加点，所有 return 之前都走到。
        self._record_run_line(value)
        if value.startswith("DONE "):
            # 引擎最后一行是成品路径；完成回调靠它定位 EPUB（issue #97）。
            # 这行同时会进日志，所以不在这里重复 _persist_log。
            self._last_artifact = value[5:].strip()
        info = parse_book_info_message(value)
        if info is not None:
            self._persist_log("Book metadata received.")
            try:
                self._show_book_info(info)
            except Exception:
                self.status.set("书籍详情显示时出了点问题；仍可以继续检查或下载。")
            return
        if value.startswith("BOOK_INFO"):
            self._persist_log("[BOOK_INFO_PARSE_ERROR] " + value[:200])
            self.status.set("书籍详情暂时读不到；仍可以继续检查或下载。")
            return
        if value.startswith("SHELF\t"):
            rows = self._parse_shelf(value)
            if rows is None:
                self._persist_log("[SHELF_PARSE_ERROR] " + value[:200])
                self.status.set("书架数据读不到，请重试或检查登录状态。")
                self._show_shelf_error()
            else:
                self._show_shelf(rows)
            return
        meta = parse_search_meta(value)
        if meta is not None:
            self._persist_log("Search metadata received.")
            self._update_card_category(*meta)
            return
        if value.startswith("FAILED "):
            self.last_failure = True
            self._persist_log(value)
            friendly = friendly_error(value)
            self._log("本次操作未完成：" + friendly)
            self.last_failure_status = friendly
            self.status.set(friendly)
            self.retry_button.pack(side="left", padx=(8, 0))
            return

        self._log(value)
        if self.current_action == "search":
            row = parse_search_row(value)
            if row is not None:
                self._add_book_card(row)
                return
        if value.startswith("[RESUME]"):
            self.status.set(value.replace("[RESUME]", "已找到本地进度：", 1).strip())
        if value.startswith("[") and "/" in value:
            try:
                current, total = value[1:].split("]", 1)[0].split("/", 1)
                self.progress.set(int(current) / max(1, int(total)))
                self.status.set(f"正在下载第 {current}/{total} 个目录章节；本地断点会自动复用。")
            except ValueError:
                pass
        if value.startswith("OMISSIONS "):
            # Already written to the log by the self._log(value) above -- writing
            # it again here put every report in the file twice.
            try:
                self.omissions = json.loads(value[len("OMISSIONS "):])
            except Exception:
                self.omissions = None
            return
        if value.startswith("[ANNOTATION]") and "were not" in value:
            # Cosmetic, and the text is intact: say so without alarming anyone
            # into thinking the book is damaged.
            self.status.set("部分章节的划线未被微信读书嵌入，已保留正文并略去这些划线。")
        if value.startswith("[IMAGE]"):
            # Cosmetic: the text is fine, the picture is gone. Say so without
            # implying the book is damaged.
            self.status.set("部分章节的图片在微信读书上已不存在，程序已保留正文、略去这些插图。")
        if value.startswith("[THROTTLE]"):
            self.status.set("微信读书触发了访问频率限制，程序已自动降低并发并退避重试。")
        if value.startswith("[THROTTLED]") and "did not clear" in value:
            self.status.set("微信读书的频率限制没有在本次运行内解除，部分章节未取到。"
                            "断点已保留，稍后点“继续下载”即可接着跑。")
        if value.startswith("[RETRY]"):
            # "网络或数据校验" was a catch-all that covered a rate limit, a
            # bad transfer and a genuinely corrupt chapter alike, so the user
            # was told to check their network while the server was throttling
            # them. Say which one it is; the worker already prints the reason.
            if "426" in value or "429" in value or "Upgrade Required" in value \
                    or "Too Many Requests" in value or "rate limit" in value:
                self.status.set("微信读书触发了访问频率限制，程序正在自动降速并退避重试；"
                                "不用重新登录，等一会儿就好。")
            else:
                self.status.set("某个章节读取失败，程序正在自动重试；已完成的章节不受影响。")
        if value.startswith("[UNRESOLVED]"):
            self.last_unresolved = True
            self.status.set("有一章的正文或划线无法安全确认。已记录并继续检查其它章节。")
        if value.startswith("[INCOMPLETE]"):
            self.last_unresolved = True
            self.status.set("扫描完成，但仍有章节需要处理，所以没有生成不完整 EPUB。点击“查看技术日志”可查看章节 UID。")
        if value.startswith("PROBE_OK;"):
            self.status.set("首章检查通过，可以开始下载。")
        if value.startswith("AUTH_OK"):
            self.auth_badge.configure(text="登录有效", text_color=self.GREEN)
            self.status.set("登录状态正常，可以搜索书籍。")

    def _handle_done(self, job: int, code: int):
        if job != self.job_seq:
            return  # a finished, superseded worker must not reset live state
        action = self.current_action
        self.process = None
        if self._service_job == job:
            self._service_job = None
        self.current_action = ""
        self._set_busy_controls(False)
        self.pause_button.configure(state="disabled")
        self.annotations_box.configure(state="readonly")
        # 暂停提示要在 finally 的详情补载之后重新落一次：补载会写“正在加载书籍详情…”，
        # 把“队列已暂停”覆盖掉，用户就看不到队列停在哪本。
        pause_note = None
        try:
            if self.last_failure:
                self._finish_failed_action(action)
            elif action == "search":
                if code != 0:
                    self.status.set("搜索没有完成。请稍后再试，或点“检查登录”确认登录状态。")
                elif not self.book_rows:
                    self.status.set("没有找到匹配的书籍。换一个书名或作者关键词试试。")
                else:
                    self.status.set(f"找到 {len(self.book_rows)} 本书。点击左侧任意一本查看详情。")
                if not self.book_rows:
                    self.result_count.configure(
                        text="没有找到匹配的书籍" if code == 0 else "搜索没有完成；请稍后再试")
                self.search_done = True
                self._finish_card_categories()
            elif action == "book-info":
                if not self.info_loaded:
                    self._restore_detail_placeholders()
                    self.status.set("书籍详情暂时读不到；仍可以继续检查或下载。")
                elif code != 0:
                    self.status.set("书籍详情没能加载出来。你仍可以点“先检查第一章”或直接开始下载。")
            elif action == "auth":
                if code == 0:
                    self.auth_badge.configure(text="登录有效", text_color=self.GREEN)
                    if not getattr(self, "_silent_auth_pending", False):
                        self.status.set("登录状态正常，可以搜索书籍。")
                elif getattr(self, "_silent_auth_pending", False):
                    # 静默检查：只把角标标成需登录，不弹说明、不抢状态栏（issue #98）。
                    self.auth_badge.configure(text="需要登录", text_color=self.RED)
                else:
                    self._report_login_problem()
                self._silent_auth_pending = False
            elif action == "shelf" and code != 0:
                self._show_shelf_error()
            elif action == "probe":
                if code == 0:
                    self.status.set("首章检查通过，可以开始下载。")
                else:
                    self.status.set("第一章没能检查通过。详情和技术日志里有具体原因，断点不会丢失。")
            elif action == "export":
                if code == 0:
                    notice = describe_omissions(self.omissions)
                    if notice:
                        # Degrading instead of failing is only an improvement if
                        # the reader is told what the finished book is missing.
                        # The bar gets the one-line form: the full paragraph
                        # grew the packed column past the window bottom and took
                        # the task buttons with it.
                        self.status.set(describe_omissions(self.omissions, compact=True))
                        # The title leads with the OUTCOME, not the gap: this is a succeeded
                        # download with notes, not a failure. The first title read as a
                        # failure and sent the user hunting for an error that does not exist.
                        # 队列运行时不能弹模态：_ask() 会阻塞 Tk 主循环，而队列续跑
                        # 就写在这个分支之后——实测一本下完弹出这条说明，队列停在
                        # 「运行中」，下一本永远不开始。说明写进日志和状态栏即可。
                        if self.queue_running:
                            self._persist_log("[OMISSIONS] %s | %s"
                                              % (self.selected_title, notice))
                        else:
                            self._show_notice("下载成功（附说明）", notice)
                    else:
                        self.status.set("下载完成，这本已收工。换下一本：在左侧搜索另一本书并点击即可。")
                    # 单本完成即定位成品（issue #97）；队列模式统一在队尾开一次。
                    if not self.queue_running and self._open_when_done():
                        self._reveal_output(self._last_artifact)
                elif self.last_unresolved:
                    self.status.set("扫描到末尾，但有章节数据不完整；没有生成不完整 EPUB。点击“查看技术日志”查看具体章节。")
                else:
                    self.status.set("下载暂时停止；已完成章节已保存，可稍后点“继续下载”。")
            # 队列：一本结束就起下一本——成功、暂停、失败都算结束。原实现把这段
            # 写在 elif action == "export" 里，而失败会走最前面的
            # `if self.last_failure` 分支，永远到不了这里：实测 汉书 打包失败后，
            # 队列里的 三字经 一直没开始，界面停在失败提示上。
            if action == "export" and self.queue_running:
                # 结果与暂停都必须指向真正在下载的那本：排队时可以点另一本
                # 浏览，selected_* 会被改成浏览的那本，用它会把用户正在看的
                # 书插回队首，真正中断的那本反而丢出队列。
                current = self._queue_book or {
                    "bookId": self.selected_id, "title": self.selected_title,
                    "author": self.selected_author}
                label = current.get("title") or current.get("bookId") or "未命名"
                if self._pause_requested:
                    # 用户按了暂停：把刚停下的这本插回队首，队列原地不动。
                    self._pause_queue()
                    pause_note = ("队列已暂停：《%s》停在已下载的章节，队列还剩 %d 本。"
                                  "点「继续队列」接着跑。"
                                  % (label, len(self.download_queue)))
                    self.status.set(pause_note)
                else:
                    success = code == 0 and not self.last_failure and not self.last_unresolved
                    reason = "" if success else (
                        self.last_failure_status or
                        ("任务退出码 %s，未完成" % code if code else "仍有未解决章节"))
                    self.queue_results.append((label, success, reason))
                    nxt = self._pop_next_book()
                    if nxt is not None:
                        reason = "；上一本未完成，断点已保留" if not success else ""
                        self.status.set("队列继续：开始下载《%s》（剩余 %d 本%s）。"
                                        % (nxt.get("title") or nxt.get("bookId", ""),
                                           len(self.download_queue), reason))
                        self._select_book(nxt, load_info=False)
                        self._start_one(nxt)
                    else:
                        self._queue_book = None
                        self.queue_running = False
                        self.queue_paused = False
                        self._queue_skipped.clear()
                        self.pause_button.configure(text="暂停下载", state="disabled")
                        failed = [r for r in self.queue_results if not r[1]]
                        self._refresh_queue_button()
                        if failed:
                            lines = "；".join(
                                "%s：%s" % (title, _tidy_reason(why))
                                for title, _ok, why in failed)
                            self.status.set("队列结束：%d 本成功，%d 本未完成。"
                                            % (len(self.queue_results) - len(failed),
                                               len(failed)))
                            self._show_notice(
                                "队列结束，有书没完成",
                                "未完成的书：" + lines + chr(10) * 2 +
                                "已下载的章节都保留，可在书架里点那本书继续下载。")
                        else:
                            self.status.set("队列已全部完成（%d 本）。"
                                            % len(self.queue_results))
                        # 队列收尾只定位一次，定位最后完成的那本（issue #97）。
                        if self._open_when_done():
                            self._reveal_output(self._last_artifact)
        finally:
            if action == "export":
                self._pause_requested = False
            self._flush_pending_book()
            if pause_note:
                self.status.set(pause_note)
            if self.queue_paused and not self._is_busy():
                self.pause_button.configure(text="继续队列", state="normal")

    def _report_login_problem(self):
        """Turn a failed auth check into one concrete next step.

        Both the non-zero-exit path and the FAILED-line path funnel through here,
        otherwise a crash-style failure leaves the user with no way forward.
        """
        if weread_login.has_credentials():
            # The button shows the account name now, so do not tell the user to
            # look for a label that is no longer there.
            self.auth_badge.configure(text="检查失败", text_color=self.RED)
            self.status.set("凭证已过期或无效。点顶栏的账号名按钮重新扫码。")
            return
        self._set_login_identity(None)
        self._refresh_logout_button()
        self.auth_badge.configure(text="需要登录", text_color=self.RED)
        self.status.set("还没有登录凭证。点“登录 / 切换账号”扫码，或手动输入 API Key。")
        if self._ask("askyesno", 
                "需要登录",
                "这台电脑还没有微信读书登录凭证。\n\n"
                "是否现在打开登录窗口？可以直接扫码，或者手动输入已有的 API Key。"):
            self.open_login()

    def _finish_failed_action(self, action: str):
        # The FAILED line already put a friendly message in the status bar;
        # here we only unstick widgets that would otherwise stay in a loading state.
        if action == "search":
            self._finish_card_categories()
            if not self.book_rows:
                self.result_count.configure(text="搜索没有完成；请稍后再试")
        elif action == "book-info":
            if not self.info_loaded:
                self._restore_detail_placeholders()
        elif action == "auth":
            self._report_login_problem()
        elif action == "shelf":
            self._show_shelf_error()

    def _finish_card_categories(self):
        for book_id, widget in self.card_widgets.items():
            label = widget.get("category")
            if label is None:
                continue
            if str(label.cget("text")).strip() in ("", "分类加载中…"):
                label.configure(text="分类：暂无信息")
                # 也记进数据里：选中这本书会 _render_page() 重建卡片，不记的话
                # 新卡片又回到「分类加载中…」，看起来像一直没加载出来。
                row = self.book_rows.get(book_id)
                if row is not None and not str(row.get("category") or "").strip():
                    row["category"] = "暂无信息"

    def _update_card_category(self, book_id: str, category: str):
        # Always record the value: the row may not be on the page on screen.
        self.book_rows.setdefault(book_id, {})["category"] = category
        widget = self.card_widgets.get(book_id)
        if widget is None:
            return
        label = widget.get("category")
        text = f"分类：{category}" if category else "分类：暂无信息"
        if label is not None:
            try:
                label.configure(text=text)
            except tk.TclError:
                pass
        self.results.set_category(book_id, text)

    def _page_slice(self) -> list[dict]:
        start = self.page_index * RESULTS_PER_PAGE
        return self.result_rows[start:start + RESULTS_PER_PAGE]

    def _page_count(self) -> int:
        if not self.result_rows:
            return 0
        return (len(self.result_rows) + RESULTS_PER_PAGE - 1) // RESULTS_PER_PAGE

    def _set_page_buttons(self, page: int, total: int) -> None:
        """Keep the pager consistent whether or not there is anything to page."""
        has_prev = page > 0
        has_next = page + 1 < total
        if total <= 1:
            self.page_label.configure(text="")
        else:
            self.page_label.configure(text=f"第 {page + 1} / {total} 页")
        self.prev_button.configure(state="normal" if has_prev else "disabled")
        self.next_button.configure(state="normal" if has_next else "disabled")
        if total <= 1:
            self.page_bar.pack_forget()
        else:
            self.page_bar.pack(side="bottom", fill="x", padx=20, pady=(0, 10),
                                after=self.queue_row)

    def _turn_page(self, delta: int) -> None:
        target = self.page_index + delta
        if target < 0 or target >= self._page_count():
            return
        self.page_index = target
        self._render_page()
        self.status.set(f"已切换到第 {target + 1} / {self._page_count()} 页。")

    def _restyle_selection(self) -> None:
        """把选中态刷到当前页的卡片上，不重建任何控件。

        _render_page() 会把整页卡片连同封面、分类、评分一起重建，点一次书
        就闪一遍占位态。选中态只是两处颜色：卡片底色和左侧 3px 绿条。
        """
        self.results.set_selected(self.selected_id)

    def _hover_card(self, book_id: str, card, entering: bool) -> None:
        """Card hover, except on the selected row (its wash must not flicker)."""
        if book_id == self.selected_id:
            return
        try:
            card.configure(fg_color=self.SUNKEN if entering else self.CARD)
        except Exception:
            pass

    def _render_page(self) -> None:
        """Rebuild the card widgets for the current page.

        Building the widgets and letting Tk repaint them is the expensive part,
        so this only ever touches one page's worth of children.
        """
        self.card_widgets.clear()
        page = self._page_slice()
        self.results.rows_changed(page)
        for item in page:
            self._register_card(item)
        self._set_page_buttons(self.page_index, self._page_count())
        self._refresh_queue_add()

    def _add_book_card(self, item: dict):
        """Record a search result, paging the list if it grew past the page."""
        bid = str(item.get("bookId") or "")
        if not bid:
            return
        known = bid in self.book_rows
        self.book_rows[bid] = dict(item)
        if known:
            # Category metadata for a card already on screen: update in place
            # rather than appending a duplicate row.
            self._update_card_category(bid, str(item.get("category") or ""))
            return
        self.result_rows.append(dict(item))
        total = self._page_count()
        self.page_index = min(self.page_index, total - 1)
        if bid in {str(row.get("bookId") or "") for row in self._page_slice()}:
            # The result belongs to the page on screen: redraw the canvas rows.
            self._render_page()
        self._refresh_pager_text()

    def _refresh_pager_text(self) -> None:
        self.result_count.configure(
            text=f"找到 {len(self.book_rows)} 本书 · 点击一项查看详情")
        self._set_page_buttons(self.page_index, self._page_count())

    def _register_card(self, item: dict):
        """Bookkeeping for one row the canvas just drew.

        The row itself is canvas items (see _ResultCanvas); this keeps the
        checkbox variable and the test-facing shims in step, then asks for the
        cover image.
        """
        bid = str(item.get("bookId") or "")
        entry = self.results.items.get(bid)
        if entry is None or not bid:
            return
        var = self._card_checks.get(bid) or tk.BooleanVar(value=False)
        self._card_checks[bid] = var
        self.card_widgets[bid] = {
            "frame": None, "bar": None,
            "cover": _CanvasText(self.results, entry["cover_text"]),
            "category": _CanvasText(self.results, entry["category"]),
            "image": None,
        }
        self._request_card_cover(bid, str(item.get("cover") or "").strip())

    def _request_card_cover(self, book_id: str, url: str):
        if not url:
            self._apply_card_cover(book_id, None)
            return
        card_box = (self.COVER_W, self.COVER_H)
        cached = self.cover_cache.get(url)
        if cached is not None and _covers_box(cached, card_box):
            self._apply_card_cover(book_id, cached)
            return

        def fetch():
            image = None
            try:
                response = requests.get(url, timeout=(5, 15))
                response.raise_for_status()
                if len(response.content) <= 8 * 1024 * 1024:
                    # Decode here, off the Tk thread: this is the expensive part.
                    image = _decode_cover(response.content, card_box)
            except Exception:
                image = None
            if len(self.cover_cache) > 64:
                self.cover_cache.clear()
            self.cover_cache[url] = image
            self.events.put(("card-cover", (book_id, image)))

        threading.Thread(target=fetch, daemon=True).start()

    def search(self):
        keyword = self.search_entry.get().strip()
        if not keyword:
            # A modal here is a trap: pressing Enter while an IME composition is
            # still active delivers an empty string, and the dialog blocks the
            # Tk main loop until it is dismissed -- which is what a stuck
            # "(未响应)" window looks like. The status bar says the same thing.
            self.status.set("请先在搜索框输入书名或关键词。")
            self._persist_log("[EMPTY_SEARCH] ignored an empty keyword")
            return
        if self._is_busy():
            self.status.set("当前有任务正在运行，等它结束再搜索。")
            return
        for widget in self.results.content.winfo_children():
            widget.destroy()
        self.book_rows.clear()
        self.card_widgets.clear()
        self.result_rows.clear()
        self.page_index = 0
        self._set_page_buttons(0, 0)
        self._refresh_queue_add()
        self.search_done = False
        self.result_count.configure(text="正在搜索微信读书…")
        self.status.set("正在搜索。稍等片刻，结果会出现在左侧。")
        # 结果只出现在「下载工坊」。在设置/书架页搜索时，不切回去的话用户会
        # 盯着原地不动的一页，以为搜索没反应。
        self._switch_page("下载工坊")
        started = False
        try:
            started = self._start_worker(["--search", keyword], "search", "正在搜索…")
        except Exception as exc:
            self._persist_log(f"[SEARCH_START_ERROR] {type(exc).__name__}: {exc}")
        if not started:
            self.result_count.configure(text="搜索没有启动；请稍后再试")
            self.status.set("搜索没有启动。请查看技术日志后重试。")

    def _select_book(self, item, load_info: bool = True):
        new_id = str(item.get("bookId", ""))
        # 点已经选中的那本：不要重排卡片、也不要再起一次读详情的 worker。
        # 原来每次点击都 _render_page() 重建整列卡片并重读详情，封面和分类
        # 一格格「加载中→已加载」闪一遍，点几下就像页面在反复刷新。
        if load_info and new_id and new_id == self.selected_id and (
                self.info_loaded or self.pending_book is not None):
            if not self.last_failure_status:
                self.status.set("已选择《%s》。" % (self.selected_title or ""))
            return
        self.selected_id = new_id
        self.selected_title = str(item.get("title", ""))
        self.selected_author = str(item.get("author", ""))
        self.book_info = dict(item)
        self.info_loaded = False
        # A finished download leaves the progress bar full and the status bar
        # talking about that book. Selecting a new book is the moment the old
        # download's story ends, so the panel visibly resets here: bar to zero,
        # status to the new selection. Without this, a user who wants to start
        # the next book has no signal that they are allowed to just... pick
        # another one -- the previous user (me) needed this written down.
        self.progress.set(0)
        if self.last_failure_status:
            # 上一次失败还没被处理：保留提示，别让"已选择新书"把它冲掉。
            self.status.set(self.last_failure_status)
        else:
            self.status.set("已选择新书：%s。加载详情后即可下载。" % (self.selected_title or ""))
        # 只重刷选中态（绿条 + 淡绿底），不重建卡片：重建会让封面、分类、
        # 评分全部先回到占位状态再填回来。
        self._restyle_selection()
        self.book_title_label.configure(text=self.selected_title or "暂无书名")
        self.author_label.configure(text=f"作者：{self.selected_author or '暂无信息'}")
        self.id_label.configure(text=f"书籍 ID：{self.selected_id or '暂无信息'}")
        if not load_info:
            # 队列路径：调用方紧接着就要起下载 worker。这里若再起一个「读详情」
            # 的 worker，_start_worker() 会看到 _is_busy() 为真而直接返回 False，
            # 队列就此静默失败（实测：点「开始队列下载」后状态停在「书籍详情已
            # 加载」，下载中一直是 0）。
            # 详情不能就此丢掉：记进 pending_book，_handle_done() 的 finally 会在
            # 空闲时（这一本或整个队列跑完）替我们加载——原来这里写 None，于是
            # 面板永远停在「下载开始后加载」，看起来一直没加载出来。
            self.pending_book = dict(item)
            self.category_label.configure(text="下载中，完成后自动加载")
            self.rating_label.configure(text="")
            self.cover.configure(text="", image=None)
            self.cover_image = None
            self._set_intro("下载完成后自动加载简介。")
            return
        if self._is_busy():
            self.pending_book = dict(item)
            self.category_label.configure(text="详情已排队，当前任务结束后自动加载")
            self.rating_label.configure(text="")
            self.cover.configure(text="排队中", image=None)
            self.cover_image = None
            self._set_intro("当前有任务正在运行；这本书的详情会在它结束后自动加载。")
            self.status.set("已选择书籍；详情已排队，当前任务结束后自动加载。")
            return
        self.pending_book = None
        self._start_book_info(item)

    def _start_book_info(self, item: dict) -> bool:
        # 占位只留一句最轻的提示：原来分类/评分/封面/简介四行同时切成「加载中」，
        # 数据回来后又一格格填回，点一次书就像整页刷新了一遍。
        self.category_label.configure(text="正在读取详情…")
        self.rating_label.configure(text="")
        self.cover.configure(text="", image=None)
        self.cover_image = None
        self._set_intro("正在读取简介…")
        self.status.set("已选择书籍，正在加载详情。")
        started = False
        try:
            started = self._start_worker(
                ["--book-info", str(item.get("bookId", ""))], "book-info", "正在加载书籍详情…")
        except Exception as exc:
            self._persist_log(f"[BOOK_INFO_START_ERROR] {type(exc).__name__}: {exc}")
        if not started:
            self._restore_detail_placeholders()
            self.status.set("详情查询没有启动。请查看技术日志后重试。")
        return started

    def _set_rating(self, text: str) -> None:
        """Colour the rating by meaning: absent data is neutral, not a warning."""
        unrated = "暂无信息" in text
        self.rating_label.configure(
            text=text, text_color=self.FAINT if unrated else self.AMBER)

    def _restore_detail_placeholders(self):
        info = self.book_info or {}
        self.category_label.configure(text="    ·    ".join(book_detail_lines(info)))
        self._set_rating(
            rating_text(info.get("newRating"), info.get("newRatingCount"))
            or "评分：暂无信息")
        if self.cover_image is None:
            url = str(info.get("cover") or "").strip()
            cached = self.cover_cache.get(url) if url else None
            detail_box = (self.DETAIL_COVER_W, self.DETAIL_COVER_H)
            if _covers_box(cached, detail_box):
                self._apply_detail_cover(cached)
            elif url:
                # The cache holds card-sized art, too small to upscale here.
                threading.Thread(target=self._download_cover, args=(url,),
                                 daemon=True).start()
            else:
                self.cover.configure(text="暂无封面", image=None)
        self._set_intro("详情暂时没有读取到；可稍后重试，或直接点“先检查第一章”。")

    def _flush_pending_book(self):
        item = self.pending_book
        if item is None:
            return
        if self._is_busy():
            return
        self.pending_book = None
        self._start_book_info(item)

    def _show_book_info(self, data):
        payload_id = str(data.get("bookId") or "").strip()
        if payload_id and self.selected_id and payload_id != self.selected_id:
            self._persist_log(f"[BOOK_INFO_STALE] ignored payload for {payload_id}; {self.selected_id} selected")
            return
        self.book_info.update(data)
        title = str(data.get("title") or "").strip() or self.selected_title
        author = str(data.get("author") or "").strip() or self.selected_author
        self.selected_title = title
        self.selected_author = author
        self.book_title_label.configure(text=title or "暂无书名")
        self.author_label.configure(text=f"作者：{author or '暂无信息'}")
        self.category_label.configure(text="    ·    ".join(book_detail_lines(data)))
        self._set_rating(rating_text(data.get("newRating"), data.get("newRatingCount"))
                         or "评分：暂无信息")
        self.id_label.configure(text=f"书籍 ID：{str(data.get('bookId') or self.selected_id) or '暂无信息'}")
        intro = str(data.get("intro") or "").strip()
        self._set_intro(intro or "暂无简介。")
        cover = str(data.get("cover") or "").strip()
        if cover:
            cached = self.cover_cache.get(cover)
            detail_box = (self.DETAIL_COVER_W, self.DETAIL_COVER_H)
            if _covers_box(cached, detail_box):
                # Already decoded at detail size by an earlier selection.
                self._apply_detail_cover(cached)
            else:
                threading.Thread(target=self._download_cover, args=(cover,),
                                 daemon=True).start()
        else:
            self.cover.configure(text="暂无封面", image=None)
        self.status.set("书籍详情已加载。请核对封面、书名和作者后再下载。")
        self.info_loaded = True

    def _download_cover(self, url):
        try:
            response = requests.get(url, timeout=(5, 15))
            response.raise_for_status()
            if len(response.content) > 8 * 1024 * 1024:
                raise ValueError("cover too large")
            # Decoded on this background thread so the Tk loop stays free.
            image = _decode_cover(response.content,
                                  (self.DETAIL_COVER_W, self.DETAIL_COVER_H))
            if len(self.cover_cache) > 64:
                self.cover_cache.clear()
            self.cover_cache[url] = image
            self.events.put(("cover", image))
        except Exception:
            self.events.put(("cover-error", ""))

    def _set_intro(self, text):
        self.intro.configure(state="normal")
        self.intro.delete("1.0", "end")
        self.intro.insert("1.0", text)
        self.intro.configure(state="disabled")
        # Size the box to its content. The page scrolls now instead of being
        # squeezed, so the old fixed 90 px has no cause left -- but a box that
        # never grows would hide long introductions behind an inner scrollbar
        # nobody asked for. 19 px per line matches the font metrics the layout
        # test uses; the floor keeps the empty state from collapsing.
        lines = max(1, text.count("\n") + 1)
        wanted = max(90, min(260, 14 + lines * 19))
        self.intro.configure(height=wanted)

    # ------------------------------------------------------------------ login

    def credential_state(self) -> dict:
        return weread_login.credentials_status()

    def open_login(self):
        """Show the login window: QR scan by default, manual entry as fallback."""
        if self.login_dialog is not None and self.login_dialog.winfo_exists():
            self.login_dialog.lift()
            self.login_dialog.focus_force()
            return
        dialog = ctk.CTkToplevel(self.root)
        dialog.title("登录微信读书")
        dialog.geometry("560x560")
        dialog.resizable(False, False)
        dialog.transient(self.root)
        dialog.configure(fg_color=self.BG)
        self.login_dialog = dialog

        ctk.CTkLabel(dialog, text="登录微信读书", text_color=self.INK,
                     font=_font(22, "bold")).pack(anchor="w", padx=26, pady=(22, 4))
        ctk.CTkLabel(dialog, text="扫码后凭证只保存在本机，不进入日志或安装包。",
                     text_color=self.MUTED, font=_font(12)).pack(anchor="w", padx=26)
        ctk.CTkFrame(dialog, height=1, fg_color=self.HAIRLINE).pack(fill="x", padx=26, pady=(16, 0))

        tabs = ctk.CTkFrame(dialog, fg_color="transparent")
        tabs.pack(fill="x", padx=26, pady=(16, 0))
        self.login_mode = tk.StringVar(value="qr")

        def make_mode(value, text):
            return ctk.CTkRadioButton(
                tabs, text=text, variable=self.login_mode, value=value,
                command=self._switch_login_mode, fg_color=self.ACCENT,
                hover_color=self.ACCENT, text_color=self.INK,
                font=_font(13))

        make_mode("qr", "扫码登录").pack(side="left", padx=(0, 20))
        make_mode("manual", "手动输入凭证").pack(side="left")

        self.login_qr_frame = ctk.CTkFrame(dialog, fg_color="transparent")
        self.login_qr_frame.pack(fill="both", expand=True, padx=26, pady=12)
        # CTkLabel cannot draw a border, so the code sits on a hairline card.
        qr_card = ctk.CTkFrame(self.login_qr_frame, fg_color=self.CARD,
                               corner_radius=self.RADIUS,
                               border_width=1, border_color=self.HAIRLINE)
        qr_card.pack(pady=(8, 8))
        self.login_qr_holder = ctk.CTkLabel(qr_card, text="正在获取二维码…",
                                            width=248, height=248, fg_color=self.CARD,
                                            corner_radius=6, text_color=self.FAINT,
                                            font=_font(12))
        self.login_qr_holder.pack(padx=8, pady=8)
        self.login_qr_status = ctk.CTkLabel(self.login_qr_frame, text="请稍候", text_color=self.MUTED,
                                            font=_font(12), wraplength=490, justify="center")
        self.login_qr_status.pack(fill="x", pady=(2, 8))

        # Hidden until the server actually asks for a code: an always-visible
        # empty OTP box next to the QR code is just noise on the common path.
        self.login_otp_row = ctk.CTkFrame(self.login_qr_frame, fg_color="transparent")
        self.login_otp_var = tk.StringVar(value="")
        self.login_otp_entry = ctk.CTkEntry(self.login_otp_row, placeholder_text="4 位验证码",
                                            width=140, height=34, corner_radius=8,
                                            fg_color=self.CARD, border_color=self.HAIRLINE,
                                            text_color=self.INK, font=_font(13),
                                            textvariable=self.login_otp_var, state="disabled")
        self.login_otp_entry.pack(side="left")
        self.login_otp_button = ctk.CTkButton(self.login_otp_row, text="提交验证码", width=110,
                                              height=34, corner_radius=8,
                                              fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER,
                                              text_color="#FFFFFF", font=_font(13),
                                              state="disabled", command=self._submit_login_otp)
        self.login_otp_button.pack(side="left", padx=(8, 0))

        qr_buttons = ctk.CTkFrame(self.login_qr_frame, fg_color="transparent")
        qr_buttons.pack(fill="x", pady=(14, 0))
        self._quiet_button(qr_buttons, "重新获取二维码", 150,
                           self._start_qr_login).pack(side="left")
        self._quiet_button(qr_buttons, "关闭", 90,
                           self.close_login).pack(side="right")

        self.login_manual_frame = ctk.CTkFrame(dialog, fg_color="transparent")

        manual_box = ctk.CTkFrame(self.login_manual_frame, fg_color=self.CARD,
                                  corner_radius=self.RADIUS,
                                  border_width=1, border_color=self.HAIRLINE)
        # Hug the content: expanding would stretch the card into a tall empty
        # white block, because the window is sized for the taller QR tab.
        manual_box.pack(fill="x", padx=0, pady=(12, 0))
        ctk.CTkLabel(manual_box, text="API Key（必填）", text_color=self.INK, anchor="w",
                     font=_font(14, "bold")).pack(anchor="w", padx=20, pady=(18, 4))
        ctk.CTkLabel(manual_box, text="在 weread.qq.com/r/weread-skills 登录后复制，格式为 wrk- 开头。",
                     text_color=self.MUTED, anchor="w", font=_font(11),
                     wraplength=460).pack(anchor="w", padx=20)
        self.manual_api_key = ctk.CTkEntry(manual_box, placeholder_text="wrk-...", height=36,
                                           corner_radius=8, fg_color=self.SUNKEN,
                                           border_color=self.HAIRLINE,
                                           text_color=self.INK, font=_font(13))
        self.manual_api_key.pack(fill="x", padx=20, pady=(8, 16))

        ctk.CTkLabel(manual_box, text="wr_skey（必填）", text_color=self.INK, anchor="w",
                     font=_font(14, "bold")).pack(anchor="w", padx=20)
        ctk.CTkLabel(manual_box, text="微信读书网页版会话 cookie。没有它可以搜书和看详情，但无法下载章节正文。",
                     text_color=self.MUTED, anchor="w", font=_font(11),
                     wraplength=460).pack(anchor="w", padx=20)
        self.manual_skey = ctk.CTkEntry(manual_box, placeholder_text="wr_skey 的值", height=36,
                                        corner_radius=8, fg_color=self.SUNKEN,
                                        border_color=self.HAIRLINE,
                                        text_color=self.INK, font=_font(13),
                                        show="•")
        self.manual_skey.pack(fill="x", padx=20, pady=(8, 12))
        self.login_manual_status = ctk.CTkLabel(manual_box, text="", text_color=self.MUTED,
                                                font=_font(12), wraplength=470,
                                                justify="left")
        self.login_manual_status.pack(fill="x", padx=20, pady=(0, 10))
        manual_buttons = ctk.CTkFrame(manual_box, fg_color="transparent")
        manual_buttons.pack(fill="x", padx=20, pady=(0, 18))
        ctk.CTkButton(manual_buttons, text="保存并使用", width=130, height=34,
                      corner_radius=8, fg_color=self.ACCENT,
                      hover_color=self.ACCENT_HOVER, text_color="#FFFFFF",
                      font=_font(13),
                      command=self._save_manual_credentials).pack(side="left")

        # Deliberately does NOT pre-fill the saved session cookie. It used to, in
        # cleartext: the dialog promises "扫码后凭证只保存在本机", and then wrote
        # that cookie straight into a visible box, so any screenshot or screen
        # recording of this window captured a live account token. The field is
        # masked now, and an existing session is announced instead of shown. The
        # api_key is left alone -- it is not a session token, and re-entering it
        # is a normal thing to do while switching accounts.
        stored = weread_login.load_saved_credentials()
        if stored.get("api_key"):
            self.manual_api_key.insert(0, stored["api_key"])
        if stored.get("cookies", {}).get("wr_skey"):
            self.login_manual_status.configure(
                text="本机已保存一份登录会话。为安全起见不再回显，如需更换请直接粘贴新的 wr_skey。",
                text_color=self.MUTED)

        self.login_qr_worker = None
        self.login_otp_ready = threading.Event()
        # Fixed size both tabs fit inside: the manual tab needs 537px of content
        # plus 44px of frame padding, and the QR tab needs ~565px of height.
        # 620x620 covers both plus room for a status message to wrap.
        dialog.geometry("620x560")

        self._start_qr_login()
        dialog.protocol("WM_DELETE_WINDOW", self.close_login)

    def _switch_login_mode(self):
        mode = self.login_mode.get()
        if mode == "qr":
            self.login_manual_frame.pack_forget()
            self.login_qr_frame.pack(fill="both", expand=True, padx=22, pady=10)
        else:
            self.login_qr_frame.pack_forget()
            self.login_manual_frame.pack(fill="both", expand=True, padx=22, pady=10)

    def close_login(self):
        self.login_cancel.set()
        self.login_otp_ready.set()
        dialog, self.login_dialog = self.login_dialog, None
        if dialog is not None:
            try:
                dialog.destroy()
            except Exception:
                pass

    def _start_qr_login(self):
        if self.login_dialog is None:
            return
        self.login_cancel.clear()
        self.login_otp_ready.clear()
        self.login_otp_var.set("")
        self._set_login_otp_enabled(False)
        self.login_qr_status.configure(text="正在获取二维码…")
        self.login_qr_holder.configure(image=None, text="正在获取二维码…")
        worker = threading.Thread(target=self._qr_login_worker, daemon=True)
        self.login_qr_worker = worker
        worker.start()

    def _set_login_otp_enabled(self, enabled):
        state = "normal" if enabled else "disabled"
        self.login_otp_entry.configure(state=state)
        self.login_otp_button.configure(state=state)
        if enabled:
            self.login_otp_row.pack(fill="x", pady=(4, 0))
            self.login_otp_entry.focus_set()
        else:
            self.login_otp_row.pack_forget()

    def _submit_login_otp(self):
        code = self.login_otp_var.get().strip()
        if not code:
            self.login_qr_status.configure(text="请先输入手机上的 4 位验证码。")
            return
        self._pending_otp = code
        self.login_otp_var.set("")
        self._set_login_otp_enabled(False)
        self.login_qr_status.configure(text="正在校验验证码…")
        self.login_otp_ready.set()

    def _qr_login_worker(self):
        """Runs off the Tk thread; every result goes through self.events."""
        session = requests.Session()
        try:
            uid, jar = weread_login.begin_login(session)
            image = weread_login.render_qr_png(weread_login.confirm_url(uid), box_size=6, border=3)
            self.events.put(("login", ("qr", image)))
        except weread_login.LoginError as exc:
            self.events.put(("login", ("error", str(exc))))
            return
        except Exception as exc:
            self.events.put(("login", ("error", f"获取二维码失败：{type(exc).__name__}")))
            return

        otp = ""
        deadline = time.monotonic() + weread_login.LOGIN_SESSION_TIMEOUT
        while time.monotonic() < deadline:
            if self.login_cancel.is_set():
                return
            try:
                result = weread_login.poll_login(session, jar, uid, otp)
            except weread_login.LoginPending:
                continue
            except weread_login.LoginError as exc:
                self.events.put(("login", ("error", str(exc))))
                return

            state, detail = weread_login.interpret_poll(result)
            if state == "ok":
                try:
                    credentials = weread_login.complete_login(session, jar, result)
                except weread_login.LoginError as exc:
                    self.events.put(("login", ("error", str(exc))))
                    return
                self.events.put(("login", ("done", credentials)))
                return
            if state in ("otp", "otp_expired"):
                otp = ""
                self.events.put(("login", ("otp", detail)))
                if state == "otp":
                    if not self._wait_for_otp(deadline):
                        return
                    otp = self._pending_otp
                continue
            if state == "expired":
                self.events.put(("login", ("error", detail)))
                return
            self.events.put(("login", ("error", detail)))
            return
        self.events.put(("login", ("error", "二维码已过期，请点击“重新获取二维码”。")))

    def _wait_for_otp(self, deadline) -> bool:
        """Block the worker thread until the user submits a code or gives up."""
        self._pending_otp = ""
        self.login_otp_ready.clear()
        while time.monotonic() < deadline:
            if self.login_cancel.wait(0.2):
                return False
            if self.login_otp_ready.is_set() and self._pending_otp:
                return True
        return False

    def _handle_login_event(self, kind: str, payload=None):
        if self.login_dialog is None or not self.login_dialog.winfo_exists():
            return
        if kind == "qr":
            photo = ctk.CTkImage(light_image=payload, dark_image=payload, size=(240, 240))
            self._image_refs.append(photo)
            self.login_qr_holder.configure(image=photo, text="")
            self.login_qr_status.configure(text="请用手机微信读书「扫一扫」扫描上方二维码。")
        elif kind == "otp":
            self.login_qr_status.configure(text=payload or "请输入手机上的验证码。")
            self._set_login_otp_enabled(True)
        elif kind == "done":
            self._finish_login(payload)
        elif kind == "error":
            self.login_qr_status.configure(text=payload)
            self._set_login_otp_enabled(False)

    def _finish_login(self, credentials: dict):
        # The engine treats weread-live-settings.lua as the mandatory base;
        # save_credentials below writes only the sealed overlay. A fresh
        # install + QR login used to end here with no base file, and every
        # worker failed with "Credential file not found" (external report
        # 2026-10-15). Write the base lua first -- the payload already
        # carries api_key -- then the overlay, mirroring the manual path.
        try:
            from first_run import write_settings as _write_base
            cookies = dict(credentials.get("cookies") or {})
            if cookies.get("wr_skey") and credentials.get("api_key"):
                _write_base(_settings_path(), str(credentials["api_key"]), cookies)
        except Exception:
            # The overlay save still proceeds; if the base write fails the
            # user sees the login card with a concrete error next launch.
            pass
        try:
            weread_login.save_credentials(credentials)
        except OSError as exc:
            self.login_qr_status.configure(text=f"登录成功，但保存凭证失败：{exc}")
            return
        name = (credentials.get("account") or {}).get("name") or ""
        who = f"（{name}）" if name else ""
        self._set_login_identity(name)
        self._refresh_logout_button()
        self.auth_badge.configure(text="登录有效", text_color=self.GREEN)
        self.status.set(f"登录成功{who}。现在可以搜索书籍了。")
        self._refresh_creds_panel()
        self.close_login()

    def _save_manual_credentials(self):
        """Save a manually entered credential pair -- into BOTH files.

        Why both: load_credentials() treats weread-live-settings.lua as the
        mandatory base and raises "Credential file not found" when it is absent.
        save_credentials() only writes the sealed session overlay, so a manual
        save on a fresh install produced a session file with no base file -- the
        save reported success and every later action failed. The inline card's
        writer (first_run.write_settings) covers the base file, so this path
        writes the base too, then the overlay, keeping the two-file contract.
        """
        api_key = self.manual_api_key.get().strip()
        skey = self.manual_skey.get().strip()
        if not api_key:
            self.login_manual_status.configure(text="请填写 API Key。")
            return
        if not skey:
            self.login_manual_status.configure(
                text="请填写 wr_skey。缺少它无法下载章节正文。")
            return
        # The base file first: without it the overlay alone is unusable, and the
        # icacls call inside save_credentials blocks the Tk thread for seconds,
        # so anything that must be checked for this save to make sense is
        # checked before that cost is paid.
        try:
            write_settings(_settings_path(), api_key,
                           cookies={"wr_skey": skey})
        except OSError as exc:
            self.login_manual_status.configure(text=f"保存失败：{exc}")
            return
        credentials = {
            "cookies": {"wr_skey": skey},
            "api_key": api_key,
            "wr_ticket": "",
            "wr_wrpa": "",
            "account": {"name": "", "user_vid": "", "login_method": "manual",
                        "login_time": int(time.time())},
        }
        try:
            weread_login.save_credentials(credentials)
        except OSError as exc:
            self.login_manual_status.configure(text=f"保存失败：{exc}")
            return
        self._set_login_identity("")
        self._refresh_logout_button()
        self.auth_badge.configure(text="登录有效", text_color=self.GREEN)
        self.status.set("凭证已保存。现在可以检查登录状态。")
        self._refresh_creds_panel()
        self.close_login()

    def _refresh_creds_panel(self):
        """Show the credential card when something is missing, hide it when not.

        Three states, three layouts -- a field that does not apply is never
        drawn, because an empty box the user cannot fill is worse than no box.
        """
        try:
            path = _settings_path()
            usable = _credentials_usable(path)
            has_key = _has_api_key(path)
        except Exception:
            return
        if usable:
            self.creds_panel.pack_forget()
            self.probe_button.grid()
            self.export_button.grid()
            return

        # Something is missing: the card takes the place of the buttons.
        self.probe_button.grid_remove()
        self.export_button.grid_remove()
        self.creds_panel.pack(fill="x", before=self.body, pady=(10, 0))
        self.creds_error.configure(text="")

        if has_key:
            # api_key is in place; only the session is missing, and that comes
            # from the QR login -- so offer the button, not a form.
            self.fields_frame.pack_forget()
            self.scan_only_frame.pack(fill="x", padx=18)
            self.creds_hint.configure(
                text="api_key 已就绪。还差 wr_skey —— 点下面的按钮扫码即可。")
            return

        # Nothing usable on disk: both fields, with the reason if there is one.
        self.scan_only_frame.pack_forget()
        self.fields_frame.pack(fill="x", padx=18)
        if path.is_file():
            self.creds_hint.configure(
                text="本机的凭证文件读不了（格式不对或已损坏），请重新填写。")
        else:
            self.creds_hint.configure(
                text="首次使用：填下面两个值。其中 wr_skey 由「扫码登录」自动获取，"
                     "只有扫码失败时才需要手动粘贴。")
        # Pre-fill api_key when the file has one, so a re-fill is not from scratch.
        try:
            from lupa.luajit21 import LuaRuntime
            raw = path.read_bytes()
            start = raw.find(b"\nreturn {")
            if start >= 0:
                lua = LuaRuntime(unpack_returned_tuples=True, encoding=None)
                table = lua.execute(raw[start + 1:])
                key = table[b"api_key"]
                if key:
                    self.creds_api_entry.delete(0, "end")
                    self.creds_api_entry.insert(0, key.decode(errors="replace"))
        except Exception:
            pass

    def _save_creds_inline(self):
        """Save what the inline card holds, then re-evaluate the panel."""
        api_key = self.creds_api_entry.get().strip()
        skey = self.creds_skey_entry.get().strip()
        problem = _validate_creds(api_key, skey)
        if problem:
            self.creds_error.configure(text=problem)
            return
        try:
            settings = _settings_path()
            settings.parent.mkdir(parents=True, exist_ok=True)
            text_body = _build_settings_lua(
                api_key, skey if skey else "",
                cookies=({"wr_skey": skey} if skey else None))
            temp = settings.with_suffix(settings.suffix + ".tmp")
            temp.write_text(text_body, encoding="utf-8")
            os.replace(temp, settings)
        except OSError as exc:
            self.creds_error.configure(text="无法写入凭证文件：%s" % exc)
            return
        self.status.set("凭证已保存。")
        self._refresh_creds_panel()

    def check_credentials_on_start(self):
        """Show the credential card in the download panel when something is missing.

        The main window always opens -- there is no dialog and no second window,
        which is the whole point after a first-run flow that popped a window up,
        resized it, and then vanished. Whatever is missing is shown as a card
        inside the download panel, next to the buttons it replaces, so the user
        acts on it in the one window they already have.
        """
        try:
            self._refresh_creds_panel()
        except Exception as exc:
            # A card that fails to build must not stop the window from opening.
            print("[FIRST_RUN] credential panel failed: %s: %s"
                  % (type(exc).__name__, exc), file=sys.stderr)
            self.status.set("凭证还没配好：点「登录 / 切换账号」填写后即可下载。")
        # 静默登录检查只在 main() 真正启动时调（start_silent_auth_check），
        # 不在本方法里：大量 GUI 测试直接构造 DesktopApp 而不走 main()，
        # 在这里发 --check-auth 会给每个测试留一个真实子进程，拖垮全量套件（#98 实测）。

    def start_silent_auth_check(self):
        """启动后静默查一次登录：只改右上角角标，不弹提示、不抢状态栏（issue #98）。

        由 main() 调用，测试直接构造 DesktopApp 时不触发——避免每个 GUI 测试
        都留下一个真实 --check-auth 子进程。凭证没配好时不发请求。
        """
        if not self._credentials_ready_for_check():
            return
        try:
            # 状态栏传当前值：_start_worker 无条件 set(status)，传空串会清掉
            # 「凭证还没配好」这类启动提示。静默只改角标，不动状态栏。
            self._silent_auth_pending = True
            if not self._start_worker(["--check-auth"], "auth", self.status.get()):
                self._silent_auth_pending = False
                return
            self.auth_badge.configure(text="检查中…", text_color=self.MUTED)
        except Exception as exc:
            # 静默检查失败不能影响窗口或用户操作，只记日志。
            self._silent_auth_pending = False
            self._persist_log("[SILENT-AUTH] 启动检查未发出：%s: %s"
                              % (type(exc).__name__, exc))

    def _credentials_ready_for_check(self) -> bool:
        """凭证文件齐备才发静默检查；新用户首次打开不会看到一次必然的失败。"""
        try:
            return bool(_credentials_usable())
        except Exception:
            return False

    def check_auth(self):
        if self._is_busy():
            self.status.set("当前有任务正在运行，等它结束再检查登录。")
            return
        self._silent_auth_pending = False
        self.auth_badge.configure(text="正在检查…", text_color=self.MUTED)
        if not self._start_worker(["--check-auth"], "auth", "正在安全检查本机登录状态…"):
            self.auth_badge.configure(text="检查失败", text_color=self.RED)
            self.status.set("登录检查没有启动。请检查程序目录后重试。")

    def _annotation_mode(self) -> _AnnotationMode:
        """The dropdown's current row; unknown labels fall back to the default.

        A stale value from an older build (or a combobox whose values drifted)
        must not raise: W3 was precisely an export that died on a label it could
        not map. Falling back keeps the download working and is visible in the
        status line.
        """
        label = self.annotations_var.get()
        for mode in _ANNOTATION_MODES:
            if mode.label == label:
                return mode
        return _DEFAULT_ANNOTATION_MODE

    def _annotation_flags(self, *, appendix: bool) -> list[str]:
        """Worker flags for the current mode. The only place they are built.

        `appendix=False` is for the first-chapter probe: probing does not write a
        book, so asking it for the appendix would only change its wording.
        """
        mode = self._annotation_mode()
        flags: list[str] = []
        if not mode.want_underlines:
            flags.append("--no-annotations")
        elif not mode.want_thoughts:
            flags.append("--no-thoughts")
        if not self._underline_marks():
            # 纯正文档的 --no-annotations 已隐含不画划线，重复传一个无妨：
            # worker 侧把两个开关收进同一个 want_underlines 推导。
            flags.append("--no-underline-marks")
        if appendix and mode.appendix_scope:
            flags.append("--unified-appendix")
            # 四档里只有「注释和想法」是 both；「注释」「想法」各收一类。
            # 显式传 scope 而不是让 worker 猜，改档位时两边不会漂。
            flags.extend(["--appendix-scope", mode.appendix_scope])
        return flags

    def _translation_mode(self) -> tuple[str, str, str]:
        """当前译文档位的 (标签, worker 取值, 说明)。"""
        label = self.translation_var.get() if hasattr(self, "translation_var") else _DEFAULT_TRANSLATION[0]
        for option in _TRANSLATION_MODES:
            if option[0] == label:
                return option
        return _DEFAULT_TRANSLATION

    def _underline_marks(self) -> bool:
        """「划线」勾选框：正文里画不画划线标记（issue #93）。默认画。"""
        return bool(self.underline_var.get()) if hasattr(self, "underline_var") else True

    def probe(self):
        if not self.selected_id:
            self._ask("showinfo", "先选择一本书", "先搜索并点击左侧的一本书，再进行章节检查。")
            return
        if self._is_busy():
            self.status.set("当前有任务正在运行，等它结束再检查第一章。")
            return
        mode = self._annotation_mode()
        args = ["--probe-book", self.selected_id] + self._annotation_flags(appendix=False)
        self._start_worker(args, "probe",
                           "正在检查这本书的第一章、划线"
                           + ("和想法…" if mode.want_thoughts else "…（已跳过想法）"))

    # ------------------------------------------------------------------
    # 排队下载（方案A）：勾选卡片 -> 加入队列 -> 开始队列下载 -> 自动续下一本
    # ------------------------------------------------------------------
    def _on_card_check(self, book_id: str) -> None:
        """勾选/取消勾选时的即时反馈；真正入队在 _enqueue_checked 里发生。

        取消勾选要真的生效：没开始就出队；运行中标记跳过。原来只改了一行状态，
        书照样会下载——用户勾错了也拦不住。
        """
        title = self.book_rows.get(book_id, {}).get("title", book_id)
        self._refresh_queue_add()
        if self._card_checks.get(book_id, tk.BooleanVar()).get():
            self._queue_skipped.discard(book_id)
            self.status.set("已勾选《%s》，点「加入队列」开始排队。" % title)
            return
        if self.queue_running:
            self._queue_skipped.add(book_id)
            self.status.set("已标记跳过《%s》：轮到它时不会下载。重新勾选可撤销。" % title)
            return
        before = len(self.download_queue)
        self.download_queue = [b for b in self.download_queue
                               if str(b.get("bookId") or "") != book_id]
        self._refresh_queue_button()
        if len(self.download_queue) != before:
            self.status.set("已从队列移除《%s》，队列还剩 %d 本。"
                            % (title, len(self.download_queue)))
        else:
            self.status.set("已取消勾选《%s》。" % title)

    def _refresh_queue_add(self) -> None:
        """结果卡片上那个「加入队列 N 本」跟着勾选数走，0 本就置灰。"""
        button = getattr(self, "queue_add_button", None)
        if button is None:
            return
        count = len(self._selected_books_by_check())
        button.configure(text="加入队列 %d 本" % count,
                         state="normal" if count else "disabled")

    def _status_all_skipped(self) -> None:
        self.pause_button.configure(text="暂停下载", state="disabled")
        self.status.set("队列里的书都被取消了，没有需要下载的项目。")

    def _selected_books_by_check(self) -> list[dict]:
        """返回勾选框为 True 的卡片对应的书籍信息（按当前结果顺序）。"""
        out = []
        for row in self.result_rows:
            bid = str(row.get("bookId") or "")
            if self._card_checks.get(bid, tk.BooleanVar()).get():
                out.append(row)
        return out

    def _refresh_queue_button(self) -> None:
        text = "队列 %d 本" % len(self.download_queue)
        if self.queue_paused:
            text += "（已暂停）"
        elif self.queue_running:
            text += "（运行中）"
        self.queue_button.configure(text=text)

    def _remove_from_queue(self, book_id: str) -> None:
        before = len(self.download_queue)
        self.download_queue = [b for b in self.download_queue
                               if str(b.get("bookId") or "") != book_id]
        self._refresh_queue_button()
        if len(self.download_queue) != before:
            self.status.set("已从队列移除，队列还剩 %d 本。" % len(self.download_queue))

    def _clear_queue(self) -> None:
        if self.queue_running:
            self.status.set("队列正在运行，先暂停再清空。")
            return
        self.download_queue.clear()
        self._queue_skipped.clear()
        self._refresh_queue_button()
        self.status.set("队列已清空。")

    def _show_queue(self) -> None:
        """队列详情：每本一行，可移除；底部清空/关闭。"""
        if not self.download_queue:
            self._ask("showinfo", "队列是空的",
                      "先勾选左侧的书，再点「加入队列」。")
            return
        dialog = ctk.CTkToplevel(self.root)
        dialog.title("下载队列（%d 本）" % len(self.download_queue))
        dialog.transient(self.root)
        dialog.resizable(False, False)
        dialog.grab_set()
        # 高度跟着书数走：固定 260 时队列只有 1 本也拉出一个大空白框，
        # 看起来像内容没加载出来。4 本以内正好贴边，更多才滚动。
        rows_height = min(260, 22 + 46 * len(self.download_queue))
        body = self._scrollable(dialog, width=460, height=rows_height,
                                      fg_color=self.CARD, corner_radius=0)
        # expand=False：让对话框按内容收缩。之前 expand=True 会把滚动区拉满
        # 整个 Toplevel，1 本书也是一个大白框。
        body.pack(fill="both", padx=14, pady=(14, 6))
        for index, book in enumerate(list(self.download_queue), 1):
            row = ctk.CTkFrame(body, fg_color="transparent")
            row.pack(fill="x", pady=2)
            ctk.CTkLabel(row, text="%d. %s" % (index, book.get("title") or book.get("bookId")),
                         text_color=self.INK, anchor="w", font=_font(12),
                         wraplength=340, justify="left").pack(side="left", fill="x", expand=True)
            self._quiet_button(row, "移除", 56,
                               lambda b=book: (self._remove_from_queue(str(b.get("bookId") or "")),
                                               dialog.destroy(), self._show_queue())
                               ).pack(side="right")
        row = ctk.CTkFrame(dialog, fg_color="transparent")
        row.pack(fill="x", padx=14, pady=(0, 14))
        self._quiet_button(row, "清空队列", 96,
                           lambda: (self._clear_queue(), dialog.destroy())).pack(side="left")
        self._quiet_button(row, "关闭", 80, dialog.destroy).pack(side="right")
        # 「开始队列下载」放在这里：它是队列自己的动作，和队列列表在一起，
        # 不用在顶栏再占一个位置。运行中显示为不可点，暂停时变「继续队列」。
        if self.queue_running:
            start_text, start_cmd, start_state = "下载中…", None, "disabled"
        elif self.queue_paused:
            start_text, start_cmd, start_state = "继续队列", self._resume_queue, "normal"
        else:
            start_text, start_cmd, start_state = "开始队列下载", self._start_queue, "normal"
        start_button = ctk.CTkButton(
            row, text=start_text, width=124, height=34, corner_radius=6,
            fg_color=self.ACCENT, hover_color=self.ACCENT_HOVER, text_color="#FFFFFF",
            font=_font(12), state=start_state,
            command=(lambda: (dialog.destroy(), start_cmd())) if start_cmd else None)
        start_button.pack(side="right", padx=(0, 8))
        dialog.protocol("WM_DELETE_WINDOW", dialog.destroy)
        dialog.update_idletasks()
        dialog.geometry("+%d+%d" % (
            self.root.winfo_rootx() + (self.root.winfo_width() - dialog.winfo_width()) // 2,
            self.root.winfo_rooty() + (self.root.winfo_height() - dialog.winfo_height()) // 2))

    def _enqueue_checked(self) -> None:
        """把当前勾选的书按结果顺序加入 download_queue（已存在的跳过）。"""
        existing = {b["bookId"] for b in self.download_queue}
        added = 0
        for row in self._selected_books_by_check():
            bid = str(row.get("bookId") or "")
            if bid in existing:
                continue
            self.download_queue.append({
                "bookId": bid,
                "title": str(row.get("title") or ""),
                "author": str(row.get("author") or ""),
            })
            existing.add(bid)
            added += 1
        self._refresh_queue_button()
        self._refresh_queue_add()
        if added:
            self.status.set("已加入队列 %d 本，共 %d 本待下载。点顶栏「队列」查看并开始。"
                            % (added, len(self.download_queue)))
        else:
            self.status.set("没有新增可加入队列的书（可能已加入或没有勾选）。")

    def _queue_args(self, book: dict) -> list[str]:
        """为一本书构造 worker 参数（与 export() 共用，保证标注语义一致）。"""
        args = [str(book["bookId"]), "--jobs", str(WORKER_JOBS)]
        # appendix=True: 这是唯一真正会写书的地方，"注释和想法" 档把它翻译成
        # --unified-appendix，让书末多出注释分册和想法册（参考 EPUB 的形态）。
        # 译文档位同理显式下发，不让 worker 猜默认值。
        return (args + self._annotation_flags(appendix=True)
                + ["--translation", self._translation_mode()[1]])

    def _start_one(self, book: dict) -> None:
        """起一本的下载（队列与单本共用）。不弹确认框，直接跑。"""
        self.progress.set(0)
        self._last_artifact = ""
        self._queue_book = {"bookId": str(book.get("bookId") or ""),
                            "title": book.get("title") or "",
                            "author": book.get("author") or ""}
        if not self._start_worker(self._queue_args(book), "export",
                                  "正在准备下载《%s》并检查本地断点…"
                                  % (book.get("title") or book.get("bookId", ""))):
            self._handle_spawn_failed("export", "Worker start rejected")

    def _start_queue(self) -> None:
        """从队首起第一本；之后由 _handle_done 自动续下一本。"""
        if not self.download_queue:
            self._ask("showinfo", "队列为空",
                      "还没有加入队列的书。先在左侧勾选要下载的书，再点「加入队列」。")
            return
        if self._is_busy():
            self.status.set("当前有任务正在运行，等它结束再开始队列。")
            return
        if not self._ask("askyesno", "开始队列下载",
                         "将按顺序下载队列中的 %d 本书，每本跑完后自动开始下一本。\n\n"
                         "已有章节会自动续传。中途可以点「暂停」停在当前这本，"
                         "队列会保留。继续吗？" % len(self.download_queue)):
            return
        self.queue_running = True
        self.queue_paused = False
        self.queue_results.clear()
        first = self._pop_next_book()
        self._refresh_queue_button()
        if first is None:
            self.queue_running = False
            self._status_all_skipped()
            return
        self._select_book(first, load_info=False)
        self._start_one(first)

    def export(self):
        if not self.selected_id:
            self._ask("showinfo", "先选择一本书", "先搜索并点击一本书，检查详情后再开始下载。")
            return
        if self._is_busy():
            self.status.set("当前有任务正在运行，等它结束再开始下载。")
            return
        mode = self._annotation_mode()
        if not self._ask("askyesno",
                "开始下载",
                f"准备下载：{self.selected_title}\n作者：{self.selected_author or '暂无信息'}\n\n"
                f"标注：{mode.label}\n"
                f"译文：{self._translation_mode()[0]}\n"
                f"划线：{'画进正文' if self._underline_marks() else '不导出'}\n\n"
                "已有章节会自动续传。若微信读书返回空章节或无法确认的划线，会记录问题并继续检查其它章节；"
                "有未解决章节时不会生成不完整 EPUB。继续吗？"):
            return
        self._start_one({
            "bookId": self.selected_id,
            "title": self.selected_title,
            "author": self.selected_author,
        })

    # ------------------------------------------------------------------
    # 应用内自更新（GitHub Releases API，薄封装：检测 -> 下载 Setup.exe -> 拉起覆盖）
    # ------------------------------------------------------------------
    def _check_for_update(self, silent: bool = False) -> None:
        """查 GitHub Releases 是否有新版本。

        网络请求放到后台线程：这条路径既被「检查更新」按钮调用，也会在启动时
        自动跑一次。以前在 Tk 线程里同步请求（超时 8s），点一下就把窗口卡住；
        启动时的旧实现在线程里跑完整流程，命中新版本时会从非 Tk 线程弹模态框。
        现在线程只负责取数据，结果经 events 回到主线程，由 _handle_update 处理。
        """
        threading.Thread(target=self._fetch_update, args=(silent,), daemon=True).start()

    def _fetch_update(self, silent: bool) -> None:
        """Runs off the Tk thread; the UI decision happens in _handle_update."""
        try:
            latest = _updater.fetch_latest()
        except Exception:
            latest = None
        self.events.put(("update", (silent, latest)))

    def _handle_update(self, silent: bool, latest) -> None:
        """On the Tk thread: decide whether to tell the user about a release."""
        if not isinstance(latest, dict) or not latest.get("version"):
            if not silent:
                self.status.set("无法检查更新，请检查网络后重试。")
                self._ask("showerror", "无法检查更新", "未能取得有效版本信息，暂时无法确认是否有新版本。")
            return
        if latest.get("prerelease") or latest.get("draft"):
            if not silent:
                self._ask("showinfo", "没有正式更新", "没有检测到可安装的正式发布版本。")
            return
        if not _updater.is_newer(_version.APP_VERSION, latest["version"]):
            if not silent:
                self._ask("showinfo", "已是最新",
                          f"当前已是最新版本 v{_version.APP_VERSION}。")
            return
        # 有新版本：与下载队列互斥——正在下载时不允许中途关程序装更新。
        if self._is_busy():
            self.status.set("检测到新版本 v%s，但当前有下载任务在跑；"
                            "请等队列跑完或暂停后再点「检查更新」。" % latest["version"])
            return
        self._offer_update(latest)

    def _offer_update(self, latest: dict) -> None:
        """弹窗展示新版本说明，用户点「下载并安装」才执行（不做后台静默强更）。"""
        notes = latest.get("notes") or "（发布者未填写更新说明）"
        answer = self._ask("askyesno", "发现新版本 v%s" % latest["version"],
                           "当前版本 v%s，发现新版本 v%s。\n\n"
                           "更新内容：\n%s\n\n"
                           "点「是」将下载安装包并覆盖安装（会保留你的导出与登录信息）。"
                           "是否现在更新？"
                           % (_version.APP_VERSION, latest["version"], notes))
        if not answer:
            return
        if self._is_busy():
            self.status.set("开始更新前检测到下载任务在跑，已取消。请先等队列结束。")
            return
        self._download_and_apply(latest)

    def _download_and_apply(self, latest: dict) -> None:
        """下载 Setup.exe 到临时目录并拉起覆盖安装。后台线程跑，避免卡 UI。"""
        self.status.set("正在下载 v%s 安装包…" % latest["version"])
        if self.check_update_button is not None:
            self.check_update_button.configure(state="disabled")

        def run():
            try:
                path = _updater.download_setup(latest["setup_url"])
            except Exception:
                path = None
            if not path:
                self.events.put(("update-failed", ("下载安装包失败，请稍后重试或手动从 GitHub 下载。",)))
                return
            try:
                if not _updater.apply_update(path):
                    self.events.put(("update-failed", ("启动安装程序失败，请手动运行下载的安装包。",)))
            except Exception:
                self.events.put(("update-failed", ("启动安装程序失败，请手动运行下载的安装包。",)))

        threading.Thread(target=run, daemon=True).start()

    def _on_update_failed(self, message: str) -> None:
        if self.check_update_button is not None:
            self.check_update_button.configure(state="normal")
        self.status.set(message)
        self._ask("showerror", "更新失败", message)

    def shutdown(self) -> None:
        """Window is closing: stop the warm worker and any export still running."""
        try:
            _LOG_WRITER.flush(timeout=3.0)   # 进程马上要退，队列里的行必须先落盘
        except Exception:
            pass
        try:
            self._service.shutdown()
        except Exception:
            pass
        process = self.process
        if process is not None:
            try:
                process.terminate()
            except Exception:
                pass

    def stop(self):
        if not self._is_busy():
            return
        if self.current_action == "export":
            self._pause_requested = True
        if self.queue_running and self.current_action == "export":
            # 队列里点暂停 = 停在这本、队列原地不动。原来的实现只是杀 worker，
            # 而 _handle_done 会立刻接下一本——用户以为整列停了，回来发现后面
            # 几本已经各自断在一半。
            self._pause_requested = True
            self.status.set("正在暂停：当前这本停下后，队列会停在这里等「继续队列」。")
        else:
            self.status.set("已请求暂停，已写入的章节会保留，下次可继续下载。")
        try:
            self.process.terminate()
        except Exception:
            pass

    def _retry_last(self):
        """重跑上一次没完成的那本（选中项仍是它时）。"""
        if self._is_busy() or not self.selected_id:
            return
        self.last_failure_status = None
        self.retry_button.pack_forget()
        self._start_one({"bookId": self.selected_id, "title": self.selected_title,
                         "author": self.selected_author})

    def _set_busy_controls(self, busy: bool) -> None:
        """任务运行时把"会起第二个 worker"的按钮置灰，而不是点了才报错。

        单 worker 模型下这些动作本来就会被拒；按钮看起来可点、点完只丢一句状态，
        用户会以为程序没反应。页面切换仍是允许的——下载中看书架/记录不需要 worker。
        """
        state = "disabled" if busy else "normal"
        for name in ("search_button", "probe_button", "export_button",
                     "queue_add_button", "login_button"):
            button = getattr(self, name, None)
            if button is None:
                continue
            try:
                button.configure(state=state)
            except Exception:
                pass
        # 队列按钮不跟着置灰：下载中打开队列看看还剩几本是合理的。
        if not busy:
            self._refresh_queue_add()

    def _on_pause_click(self):
        if self.queue_paused:
            self._resume_queue()
        else:
            self.stop()

    def _resume_queue(self):
        """从暂停处继续：队首是刚才被中断的那本（暂停时已插回队首）。"""
        if not self.queue_paused or self._is_busy():
            return
        self.queue_paused = False
        self.queue_running = True
        self.pause_button.configure(text="暂停下载", state="disabled")
        nxt = self._pop_next_book()
        if nxt is None:
            self.queue_running = False
            self.status.set("队列已全部完成。")
            return
        self._select_book(nxt, load_info=False)
        self._start_one(nxt)

    def _pause_queue(self):
        """Keep the book that was actually running retryable after a pause or failed start."""
        self._pause_requested = False
        self.queue_running = False
        self.queue_paused = True
        current = self._queue_book or {"bookId": self.selected_id,
                                       "title": self.selected_title,
                                       "author": self.selected_author}
        if current["bookId"] and not any(book["bookId"] == current["bookId"] for book in self.download_queue):
            self.download_queue.insert(0, current)
        # 暂停后 _queue_book 不再指向任何在跑的书；恢复时 _start_one 会重新设置。
        self._queue_book = None
        self.pause_button.configure(text="继续队列", state="normal")
        self._refresh_queue_button()

    def _pop_next_book(self):
        """取下一本，跳过运行中被取消勾选的书。"""
        while self.download_queue:
            book = self.download_queue.pop(0)
            if str(book.get("bookId") or "") in self._queue_skipped:
                self._queue_skipped.discard(str(book.get("bookId") or ""))
                continue
            return book
        return None

    def open_output(self):
        OUTPUT.mkdir(parents=True, exist_ok=True)
        os.startfile(str(OUTPUT))

    def _open_when_done(self) -> bool:
        """当前是否要在下载完成后定位成品（以界面上的勾选为准）。"""
        if hasattr(self, "open_when_done_var"):
            return bool(self.open_when_done_var.get())
        return bool(self._prefs.get("open_output_when_done"))

    def _save_open_when_done(self):
        """把「完成后定位成品」写进界面偏好（issue #97）。"""
        self._prefs["open_output_when_done"] = bool(self.open_when_done_var.get())
        save_ui_prefs(self._prefs)

    def _save_export_pref(self, key: str, value):
        """下载卡片的档位变化即时写回偏好（issue #98）。"""
        if self._prefs.get(key) == value:
            return
        self._prefs[key] = value
        save_ui_prefs(self._prefs)

    def _reveal_output(self, artifact: str = ""):
        """打开导出目录；有成品文件时在资源管理器里选中它。

        issue #100：`/select,` 与路径必须分成两个 argv。合成一个字符串时，含空格
        的路径会被 Python 整体加引号，explorer 不认这层引号、在空格处截断，最后
        定位失败并回退到「文档」库（本机实测：合并写法完全不开窗，拆分写法正确
        开窗并选中）。Popen 返回码不可靠——explorer 成功也常返回 1，不看它。
        选中失败时退回成品所在目录，最后才开导出根目录。
        """
        target = Path(artifact) if artifact else None
        if target is not None and target.is_file():
            try:
                subprocess.Popen(["explorer", "/select,", str(target)])
                return
            except Exception as exc:
                self._persist_log("[REVEAL] 定位成品失败：%s" % exc)
        if target is not None and target.parent.is_dir():
            try:
                os.startfile(str(target.parent))
                return
            except Exception as exc:
                self._persist_log("[REVEAL] 打开成品目录失败：%s" % exc)
        self.open_output()

    def open_logs(self):
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        os.startfile(str(LOG_DIR))

    def logout(self):
        """Drop the saved session, and be honest about what survives.

        The engine treats weread-live-settings.lua as a mandatory base and only
        merges session-cookies.json over it, so deleting the JSON is a *refresh
        reset*, not a full logout. Claiming otherwise would leave the user still
        signed in, staring at a button that now says "logged out".
        """
        if self._is_busy():
            self.status.set("当前有任务在运行，请先暂停或等它结束再退出登录。")
            return

        # 三选一：两档删除范围各有真实后果，不能再拿"是/否"让人猜。
        scope = self._ask_choice(
            "退出登录",
            "仅退出会话：删除扫码 cookie（session-cookies.json），api_key 保留，"
            "下次打开直接可用。\n\n"
            "彻底清除：两个凭证文件都删，下次需要重新扫码并重抄一次 api_key。",
            [("仅退出会话", "session"), ("彻底清除", "all")])
        if scope not in ("session", "all"):
            return

        try:
            removed = weread_login.clear_credentials()
        except OSError as exc:
            self._persist_log(f"[LOGOUT_ERROR] {type(exc).__name__}: {exc}")
            self.status.set(f"退出登录失败：{exc}")
            return
        if not removed and scope == "session":
            self.status.set("本机没有已保存的登录会话，无需退出。")
            self._set_login_identity(None)
            self.logout_button.configure(state="disabled")
            return

        if scope == "all":
            # 只有「彻底清除」才动基础凭证文件。路径必须走 _settings_path()：它经由
            # weread_core.PRIVATE 解析，那是资料目录唯一的所有者，测试也都 patch 它
            # 来做重定向（早期版本自己用 %LOCALAPPDATA% 手拼，害得 logout 的测试
            # 删掉开发者本人的真实凭证）。
            try:
                base = _settings_path()
                if base.is_file():
                    base.unlink(missing_ok=True)
                    removed = True
                    self._persist_log("[LOGOUT] weread-live-settings.lua removed")
            except OSError as exc:
                self._persist_log(f"[LOGOUT_ERROR] failed to remove SETTINGS: {exc}")
                self.status.set("会话已清除，但基础凭证删除失败；未完成彻底清除。")
                self._refresh_logout_button()
                return

        if not removed:
            self.status.set("本机没有已保存的登录凭证，无需退出。")
            self._set_login_identity(None)
            self._refresh_logout_button()
            return

        self._set_login_identity(None)
        self.logout_button.configure(state="disabled")
        if scope == "all":
            self._persist_log("[LOGOUT] session-cookies.json and weread-live-settings.lua removed by the user")
            self.status.set("已彻底清除本地凭证。下次启动需重新扫码 + 重抄一次 api_key。")
            self._persist_log("[LOGOUT] full credential wipe completed by the user")
        else:
            self._persist_log("[LOGOUT] session-cookies.json removed; api_key kept")
            self.status.set("已退出登录：扫码会话已删除，api_key 保留，下次打开直接可用。")

    def _refresh_logout_button(self):
        """Only offer 退出登录 when there is actually something to log out of.

        Keyed on has_saved_session() rather than has_credentials(): the session
        this button deletes is a cookie jar, and a jar without an api_key still
        signs the user in. Requiring the api_key meant the button stayed greyed
        out on a working login, leaving no way to sign out from the window.
        """
        try:
            ready = weread_login.has_saved_session()
        except Exception:
            ready = False
        self.logout_button.configure(state="normal" if ready else "disabled")




def main() -> int:
    if FROZEN and len(sys.argv) > 1:
        raise SystemExit("The GUI executable does not accept worker commands.")
    if not is_first_instance(SINGLE_INSTANCE_KEY, APP_TITLE):
        # Another copy already owns this program's slot; it has just been
        # brought forward. Starting a second window would mean a second worker
        # and two processes fighting over the same session file.
        return 0
    root = ctk.CTk()
    # 窗口按屏幕可用高度收一收：窗口高 897 时，在 1080p 屏幕上如果被系统摆到
    # 偏下的位置，底边会压到任务栏下面——「退出登录 / 查看技术日志 / 打开下载
    # 目录」那排按钮就看不见了（用户的照片就是这样）。这里按屏幕尺寸取一个
    # 不会越界的高度，并居中。
    try:
        screen_w = root.winfo_screenwidth()
        screen_h = root.winfo_screenheight()
        width = min(1418, max(1000, int(screen_w * 0.92)))
        height = min(897, max(640, screen_h - 160))
        root.geometry("%dx%d+%d+%d" % (
            width, height,
            max(0, (screen_w - width) // 2),
            max(0, (screen_h - height) // 3)))
    except Exception:
        pass
    # The main window opens immediately -- always. The earlier design hid the
    # window and ran a credential wizard first, so a new user's first experience
    # was a small dialog appearing, then nothing until it was dismissed, and on
    # some paths it came back a second time for no visible reason. The window is
    # the program; it is what the user asked for. Missing credentials are a
    # state the window itself handles: the download panel says what is missing
    # and offers the entry point, and nothing has to be filled in anywhere else.
    app = DesktopApp(root)
    try:
        app.check_credentials_on_start()
        # issue #98：启动静默检查登录（只改角标）。放在 main() 而非
        # check_credentials_on_start 里，避免每个直接构造 DesktopApp 的 GUI
        # 测试都起一个真实 --check-auth 子进程、拖垮全量测试。
        app.start_silent_auth_check()
    except Exception as exc:
        # A credential check must never stop the window from opening. Logged and
        # carried on: the panel's own state tells the user what to do next.
        print("[FIRST_RUN] credential check failed: %s: %s"
              % (type(exc).__name__, exc), file=sys.stderr)
    # 启动后后台把常驻 worker 拉起来：第一次搜索/点书就不用再等它启动。
    # 覆盖安装后的第一次启动会被 Defender 扫描十几秒，放在后台线程里不挡窗口。
    try:
        threading.Thread(target=app._service.warm, daemon=True).start()
    except Exception as exc:
        print("[SERVICE] warm-up failed: %s: %s" % (type(exc).__name__, exc),
              file=sys.stderr)
    # 启动后静默查一次更新：无网络/无新版本一律不打扰；发现新版本且非忙才弹提示。
    # _check_for_update 自己起后台线程，结果经 events 回到 Tk 线程再弹窗。
    try:
        app._check_for_update(silent=True)
    except Exception as exc:
        print("[SELF_UPDATE] startup check failed: %s: %s"
              % (type(exc).__name__, exc), file=sys.stderr)
    root.mainloop()
    app.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
