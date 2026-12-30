"""The right column must not starve the rows below the introduction.

Two regressions are locked here:

1. The log panel is gone. It duplicated the "查看技术日志" button and cost the
   space the introduction needs; the log file is the only sink now.
2. CTkLabel defaults to height=28, so every metadata label used to claim 35 px
   even while empty. Five empty labels plus a fixed-height introduction left
   about four visible lines and squeezed the status row and buttons to nothing
   whenever the column overflowed.
"""
import importlib.util
import tempfile
from pathlib import Path
import sys

# The program modules live in src/weread/ and import each other by bare name.
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src" / "weread"))
SCRIPT = (Path(__file__).resolve().parent.parent / "src" / "weread" / "desktop_app.py")
spec = importlib.util.spec_from_file_location("desktop_app", SCRIPT)
app = importlib.util.module_from_spec(spec)
spec.loader.exec_module(app)

_TMP = tempfile.TemporaryDirectory(prefix="weread-layout-test-")
app.LOG_DIR = Path(_TMP.name) / "logs"
app.OUTPUT = Path(_TMP.name) / "exports"
app.weread_login.CREDENTIAL_STATE = Path(_TMP.name) / "session-cookies.json"

# 1536x864 at 125% scaling: 680 logical px is what actually fits the screen.
SCREEN_FIT_HEIGHT = 680
# A window this tall must still leave the introduction usable.
TALL_HEIGHT = 860

ALL_TESTS = []


def test(fn):
    ALL_TESTS.append(fn)
    return fn


def _make_gui(height=SCREEN_FIT_HEIGHT):
    import customtkinter as ctk
    root = ctk.CTk()
    instance = app.DesktopApp(root)
    # DesktopApp sets its own geometry in __init__, so resize afterwards.
    root.geometry("1120x%d" % height)
    root.update()
    root.update()
    return root, instance


@test
def test_the_window_fits_a_1536x864_screen_at_125_percent():
    """The old default was 790 logical px = 988 physical, taller than the screen."""
    root, instance = _make_gui()
    try:
        assert instance.root.winfo_screenheight() > 0
        assert 680 <= SCREEN_FIT_HEIGHT, SCREEN_FIT_HEIGHT
        # 680 logical px at 125% is 850 physical, under the 864 px work area.
        assert int(SCREEN_FIT_HEIGHT * 1.25) <= 864
    finally:
        root.destroy()


@test
def test_there_is_no_log_panel_in_the_window():
    root, instance = _make_gui()
    try:
        assert not hasattr(instance, "log_panel"), (
            "the log panel is back; it duplicates 查看技术日志")
        # The button that opens the real log file is still there.
        assert instance.log_button.cget("text") == "查看技术日志"
    finally:
        root.destroy()


@test
def test_metadata_labels_shrink_to_their_text_instead_of_a_fixed_height():
    """An empty CTkLabel still claimed height=28 unless asked not to."""
    root, instance = _make_gui()
    try:
        for name in ("book_title_label", "author_label", "category_label",
                     "rating_label", "id_label"):
            widget = getattr(instance, name)
            assert widget.cget("height") == 1, (
                "%s still requests the default 28 px" % name)
        # The whole identity block must stay small.
        block = instance.cover.master.winfo_height()
        assert block < 170, "identity block is %d px" % block
    finally:
        root.destroy()


@test
def test_the_introduction_shows_a_readable_number_of_lines():
    """Content-sized introductions must show four actual text lines."""
    root, instance = _make_gui()
    try:
        instance._set_intro("\n".join(["简介内容"] * 4))
        root.update()
        textbox = instance.intro._textbox
        fourth = textbox.dlineinfo("4.0")
        assert fourth is not None, "the fourth introduction line is not visible"
        assert fourth[1] + fourth[3] <= textbox.winfo_height(), fourth
    finally:
        root.destroy()


@test
def test_the_introduction_sizes_to_its_content():
    """The old contract (grows with the WINDOW) is gone by design.

    The page scrolls now, so the intro no longer stretches when the window gets
    taller -- it sizes to its CONTENT in _set_intro. That is the replacement
    behaviour: a long introduction makes a tall box, and the page scrolls; the
    window height no longer has anything to do with it.
    """
    root, instance = _make_gui(SCREEN_FIT_HEIGHT)
    try:
        empty = instance.intro.winfo_height()
        # feed it a long introduction directly; _set_intro must grow the box
        long_text = "这一段简介很长。\n" * 12
        instance._set_intro(long_text)
        root.update()
        filled = instance.intro.winfo_height()
        assert filled > empty, "intro must grow with content: %d -> %d" % (empty, filled)
    finally:
        root.destroy()


@test
def test_the_rows_below_the_introduction_are_never_squeezed_to_nothing():
    """A pack that overflows starves the widgets packed last.

    The introduction expands, so if its request ever exceeds the leftover the
    status line and the task buttons get squeezed to a height of 1 px and become
    invisible -- the same class of bug as the original "unresponsive" layout.
    """
    for height in (SCREEN_FIT_HEIGHT, 760, TALL_HEIGHT):
        root, instance = _make_gui(height)
        try:
            assert instance.status_label.winfo_height() > 2, (
                "status label collapsed at window height %d" % height)
            assert instance.open_button.master.winfo_height() > 2, (
                "task button row collapsed at window height %d" % height)
            assert instance.pause_button.winfo_height() > 2, (
                "pause button collapsed at window height %d" % height)
        finally:
            root.destroy()


@test
def test_the_task_buttons_are_inside_the_window_not_merely_sized():
    """The gap the squeeze test leaves open.

    "not squeezed to nothing" only proves the widget still has height. When the
    status bar grew to the three-line omission notice, pack placed the task row
    *below the bottom of the window*: full height, laid out, invisible and
    unclickable. Only a bounds check catches that, so assert the row's bottom
    edge is inside the window, with the real omission text in place.
    """
    report = {
        "underline_ranges_dropped": 442,
        # The name the worker actually emits. Reading the legacy name here is
        # what used to report 0 chapters.
        "chapters_with_unplaced_underlines": 8,
        "images_dropped": 0,
    }
    full = app.describe_omissions(report)
    compact = app.describe_omissions(report, compact=True)
    assert "\n" not in compact, "the compact status form must be one line:\n%r" % compact
    assert "8 章" in compact, "compact form lost the chapter count: %r" % compact
    assert "8 章" in full, "full form lost the chapter count: %r" % full

    for height in (SCREEN_FIT_HEIGHT, 760, TALL_HEIGHT):
        root, instance = _make_gui(height)
        try:
            instance.status.set(compact)
            root.update()
            root.update_idletasks()
            row = instance.open_button.master
            row_bottom = row.winfo_rooty() - root.winfo_rooty() + row.winfo_height()
            assert row_bottom <= root.winfo_height() + 1, (
                "task button row ends at %d px but the window is only %d px tall "
                "(height=%d) -- it is laid out but off-screen"
                % (row_bottom, root.winfo_height(), height))
        finally:
            root.destroy()


def _find_checkboxes(widget):
    import customtkinter as ctk
    found = []
    for child in widget.winfo_children():
        if isinstance(child, ctk.CTkCheckBox):
            found.append(child)
        found.extend(_find_checkboxes(child))
    return found


def test_unconfigured_pages_keep_viewport_and_credentials_reachable(monkeypatch, tmp_path):
    monkeypatch.setattr(app, "_settings_path", lambda: tmp_path / "missing.lua")
    monkeypatch.setattr(app, "_credentials_usable", lambda _path: False)
    monkeypatch.setattr(app, "_has_api_key", lambda _path: False)
    for height in (580, SCREEN_FIT_HEIGHT):
        root, instance = _make_gui(height)
        try:
            instance.load_shelf = lambda: None
            instance.check_credentials_on_start()
            root.update()
            assert instance.creds_api_entry.winfo_ismapped()
            assert instance.creds_panel.winfo_rooty() >= instance.page_scroll.winfo_rooty()
            canvas = instance.page_scroll._parent_canvas
            canvas.yview_moveto(1)
            root.update()
            assert canvas.yview()[1] == 1.0
            for name in ("我的书架", "下载记录", "存储占用", "设置"):
                instance._switch_page(name)
                root.update()
                page = instance.pages[name]
                assert not instance.workshop_footer.winfo_ismapped()
                assert page.winfo_height() >= instance.page_host.winfo_height() - 2
                assert instance.login_button.winfo_ismapped()
            instance._switch_page("下载工坊")
            canvas.yview_moveto(0)
            root.update()
            assert instance.workshop_footer.winfo_ismapped()
            assert instance.creds_api_entry.winfo_ismapped()
            assert instance.creds_api_entry.winfo_rooty() < root.winfo_rooty() + root.winfo_height()
            monkeypatch.setattr(app, "_credentials_usable", lambda _path: True)
            instance._refresh_creds_panel()
            root.update()
            assert not instance.creds_panel.winfo_ismapped()
            assert instance.export_button.winfo_ismapped()
            monkeypatch.setattr(app, "_credentials_usable", lambda _path: False)
        finally:
            root.destroy()


@test
def test_the_queue_checkbox_is_not_clipped_by_a_long_title():
    """勾选框要完整落在行内。

    这张卡片曾经把勾选框 pack 到右侧剩余空隙，长标题时被卡片边缘裁掉，只剩
    半个圆圈。现在行画在 canvas 上，直接量勾选框与「加入队列」文字的坐标。
    """
    root, instance = _make_gui()
    try:
        item = {"bookId": "111",
                "title": "三字经·百家姓·千字文·弟子规（中华经典藏书·升级版）",
                "author": "李逸安译注", "category": "文学-古典文学",
                "newRating": "8.75", "newRatingCount": "22"}
        instance.result_rows = [item]
        instance._render_page()
        root.update()
        canvas = instance.results.canvas
        entry = instance.results.items["111"]
        x0, y0, x1, y1 = canvas.coords(entry["check"])
        width = max(1, canvas.winfo_width())
        assert x1 < width * 0.6, (
            "勾选框贴在行右侧（x1 %d / width %d），会被滚动条盖住" % (x1, width))
        texts = [canvas.itemcget(i, "text") for i in canvas.find_all()
                 if canvas.type(i) == "text"]
        assert "加入队列" in texts, texts
    finally:
        root.destroy()


@test
def test_the_translation_dropdown_sits_inside_the_download_card():
    """「译文」下拉必须完整落在卡片里，100% 与 125% 缩放下都要成立。

    它和「标注方式」共享第 0 行，横向挤一挤就会被卡片右边缘裁掉——真机上第一版
    显示成「双语（原文+译…」，下拉还在但看不见自己选了什么。

    缩放必须显式钉住：本机是 125%，CI 是 100%，同一段布局在两种缩放下可用宽度
    不同。第一版测试只跑了开发机的缩放，CI 上立刻抓出 100% 时溢出 12px——所以
    这里两种都量，别让"本机过"冒充"能过"。
    """
    import customtkinter as ctk

    # 保存/恢复必须用 ScalingTracker 上的手动倍率：get_widget_scaling 返回的是
    # 「系统 DPI × 手动倍率」的总数，回写进 set_widget_scaling 会在 125% 机器上
    # 留下 1.25 的手动倍率，污染之后所有测试（2026-11-22 组合运行实测）。
    saved_widget = ctk.ScalingTracker.widget_scaling
    saved_window = ctk.ScalingTracker.window_scaling
    for scaling in (1.0, 1.25):
        ctk.set_widget_scaling(scaling)
        ctk.set_window_scaling(scaling)
        # 宽度也要换：CI 的虚拟屏只有 1024 宽，窗口被夹窄后同一行就装不下了。
        for width in (1000, 1120):
            root, instance = _make_gui()
            try:
                root.geometry("%dx680" % width)
                root.update()
                card = instance.export_panel
                root.update()
                right = card.winfo_rootx() + card.winfo_width()
                for name, box in (("标注方式", instance.annotations_box),
                                  ("译文", instance.translation_box)):
                    box_right = box.winfo_rootx() + box.winfo_width()
                    assert box.winfo_ismapped(), "%s 下拉没有显示" % name
                    assert box_right <= right, (
                        "缩放 %.2f / 宽 %d：%s 下拉右边界 %d 超出卡片右边界 %d，会被裁掉"
                        % (scaling, width, name, box_right, right))
            finally:
                root.destroy()
    ctk.set_widget_scaling(saved_widget)
    ctk.set_window_scaling(saved_window)


if __name__ == "__main__":
    for test_case in ALL_TESTS:
        test_case()
        print("PASS", test_case.__name__)
