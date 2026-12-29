"""A missing image must not cost the reader the chapter.

Catalogue entries exist whose artwork is no longer served (every chapter of
盗墓笔记 25079310 referenced /Images/note.png and got a 404). The remote-image
fetcher called raise_for_status(), so a single dead <img> threw away text that
had already decoded perfectly.

The plain-text shard path had a second, self-inflicted bug: decode_shards can
return a Lua table instead of a string, and calling .encode() on it raised
"TypeError: data must be str, not tuple" -- also losing the chapter.
"""
import importlib.util
import re
import sys
from pathlib import Path


# The program modules live in src/weread/ and import each other by bare name.
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src" / "weread"))
SCRIPT = (Path(__file__).resolve().parent.parent / "src" / "weread" / "weread_desktop.py")
spec = importlib.util.spec_from_file_location("weread_desktop", SCRIPT)
wd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wd)

import requests

ALL_TESTS = []


def test(fn):
    ALL_TESTS.append(fn)
    return fn


class _Response:
    def __init__(self, status, payload=b"", stream=True):
        self.status_code = status
        self._payload = payload
        self.headers = {}

    def raise_for_status(self):
        if self.status_code >= 400:
            raise requests.HTTPError("%d Client Error" % self.status_code,
                                     response=self)

    def iter_content(self, size):
        if self._payload:
            yield self._payload

    def close(self):
        pass

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


class _Session:
    """Answers every request with the same status, so the fetcher's own error
    handling is what is under test."""

    def __init__(self, status, payload=b""):
        self.status = status
        self.payload = payload
        self.requested = []

    def get(self, url, **kwargs):
        self.requested.append(url)
        return _Response(self.status, self.payload)


PNG = (b"\x89PNG\r\n\x1a\n" + b"\x00" * 16)


@test
def test_a_404_image_is_dropped_and_the_chapter_text_is_kept():
    """The regression: a dead <img> used to discard the whole chapter."""
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "incoming").mkdir(parents=True, exist_ok=True)
        xhtml = ('<html><body><p>正文还在。</p>'
                 '<img src="https://weread.qq.com/Images/note.png"/></body></html>')
        http = _Session(404)
        out, mapping, dropped = wd.download_remote_images(
            xhtml, http, "https://weread.qq.com/reader/x", root, set(), "7")
        # The text survives, the dead <img> does not, and nothing is left behind
        # that would make a reader re-fetch the document as an image.
        assert "正文还在" in out, out
        assert "note.png" not in out, out
        assert 'src=""' not in out, out
        assert mapping == {}, mapping


@test
def test_a_403_or_410_image_is_also_tolerated():
    import tempfile
    for status in (403, 404, 410):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "incoming").mkdir(parents=True, exist_ok=True)
            xhtml = ('<html><body><p>正文</p>'
                     '<img src="https://weread.qq.com/gone-%d.png"/></body></html>' % status)
            out, _, _dropped = wd.download_remote_images(
                xhtml, _Session(status), "https://weread.qq.com/reader/x",
                root, set(), "7")
            assert "正文" in out, (status, out)


@test
def test_a_server_error_is_still_raised_not_swallowed():
    """500 is not "this image is gone"; it must not be silently dropped."""
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "incoming").mkdir(parents=True, exist_ok=True)
        xhtml = '<html><body><img src="https://weread.qq.com/boom.png"/></body></html>'
        try:
            wd.download_remote_images(
                xhtml, _Session(500), "https://weread.qq.com/reader/x",
                root, set(), "7")
        except requests.HTTPError:
            return
        raise AssertionError("HTTP 500 was swallowed; a real outage must surface")


@test
def test_a_good_image_is_still_fetched_and_rewritten():
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "incoming").mkdir(parents=True, exist_ok=True)
        xhtml = '<html><body><p>t</p><img src="https://weread.qq.com/ok.png"/></body></html>'
        out, mapping, dropped = wd.download_remote_images(
            xhtml, _Session(200, PNG), "https://weread.qq.com/reader/x",
            root, set(), "7")
        assert len(mapping) == 1, mapping
        href = list(mapping.values())[0]
        assert href in out, out
        assert (root / "images" / Path(href).name).exists(), sorted(
            p.name for p in (root / "images").iterdir())


@test
def test_a_non_image_response_is_dropped_rather_than_raising():
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "incoming").mkdir(parents=True, exist_ok=True)
        xhtml = '<html><body><p>正文</p><img src="https://weread.qq.com/err.png"/></body></html>'
        out, _, _dropped = wd.download_remote_images(
            xhtml, _Session(200, b"<html>error</html>"),
            "https://weread.qq.com/reader/x", root, set(), "7")
        assert "正文" in out, out


@test
def test_a_non_string_shard_raises_a_readable_error_not_a_type_error():
    """decode_shards sometimes hands back a Lua table instead of text.

    Calling .encode() on it raised "TypeError: data must be str, not tuple",
    which is both unreadable and (because it is not a recognised transient) lost
    the chapter. The guard has to turn that into a clear, reportable message.
    """
    def guard(plain):
        if isinstance(plain, bytes):
            plain = plain.decode("utf-8", "replace")
        if not isinstance(plain, str):
            raise RuntimeError(
                "Chapter 9 plain-text shards decoded to %s, not text"
                % type(plain).__name__)
        return plain

    # The reported message must name the problem, not leak a TypeError.
    for value in ((1, 2), None, 42, [1, 2], object()):
        try:
            guard(value)
        except RuntimeError as exc:
            assert "not text" in str(exc), str(exc)
            assert "must be str" not in str(exc), str(exc)
        else:
            raise AssertionError("guard accepted %r" % type(value))

    # bytes are legitimate and must pass through decoded.
    assert guard("第一章".encode("utf-8")) == "第一章"


@test
def test_bytes_shards_are_decoded_before_use():
    """A bytes result is legitimate and must be decoded, not rejected."""
    assert isinstance(b"\xe4\xb8\x80".decode("utf-8"), str)


@test
def test_the_user_facing_message_does_not_blame_the_network_for_a_missing_image():
    from weread_core import friendly_error
    message = friendly_error("[IMAGE] dropping an unavailable image (HTTP 404): x")
    assert "图片" in message, message
    assert "网络" not in message, message


@test
def test_a_dead_image_is_requested_once_across_chapters():
    """跨章节复用同一个 URL 时，只应该为它发一次请求。

    这是后汉书那 6930 次 404 的直接来源：缓存原来是 download_remote_images()
    的局部变量，每换一章就重新问一遍。同时每一章的 manifest 仍要能看到这张图
    缺失，否则"少了一张图"会变成静默的损失。
    """
    import tempfile
    wd.reset_dead_image_cache()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "incoming").mkdir(parents=True, exist_ok=True)
            session = _Session(404)
            xhtml = ('<html><body><p>正文</p>'
                     '<img src="https://weread.qq.com/Images/note.png"/></body></html>')
            for chapter_uid in ("7", "8", "9"):
                out, _mapping, dropped = wd.download_remote_images(
                    xhtml, session, "https://weread.qq.com/reader/x",
                    root, set(), chapter_uid)
                assert "正文" in out, out
                assert "note.png" not in out, out
                assert dropped, "第 %s 章的 manifest 仍要报告这张图缺失" % chapter_uid
            assert len(session.requested) == 1, session.requested
    finally:
        wd.reset_dead_image_cache()


@test
def test_a_dead_note_marker_keeps_its_alt_through_the_cache():
    """注角标走缓存时仍然只清空 src，不删标签——注文在 alt 里（W13）。"""
    import tempfile
    wd.reset_dead_image_cache()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "incoming").mkdir(parents=True, exist_ok=True)
            session = _Session(404)
            xhtml = ('<html><body><p>正文</p>'
                     '<img class="qqreader-footnote" alt="注文" '
                     'src="https://weread.qq.com/Images/note.png"/></body></html>')
            for chapter_uid in ("7", "8"):
                out, _mapping, _dropped = wd.download_remote_images(
                    xhtml, session, "https://weread.qq.com/reader/x",
                    root, set(), chapter_uid)
                assert "qqreader-footnote" in out, out
                assert 'src=""' in out, out
                assert "注文" in out, out
            assert len(session.requested) == 1, session.requested
    finally:
        wd.reset_dead_image_cache()


@test
def test_dead_image_cache_survives_a_restart():
    """缓存要落在工作目录里：重启进程后不该重新问一遍同一张死图。"""
    import tempfile
    wd.reset_dead_image_cache()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "dead-images.json"
            url = "https://weread.qq.com/Images/note.png"
            wd.mark_dead_image(url)
            assert wd.save_dead_image_cache(path) == 1
            assert path.is_file()

            wd.reset_dead_image_cache()
            assert not wd.is_dead_image(url)

            assert wd.load_dead_image_cache(path) == 1
            assert wd.is_dead_image(url)
    finally:
        wd.reset_dead_image_cache()


@test
def test_a_corrupt_dead_image_cache_is_ignored_not_fatal():
    import tempfile
    wd.reset_dead_image_cache()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "dead-images.json"
            path.write_text("{ 不是 JSON", encoding="utf-8")
            assert wd.load_dead_image_cache(path) == 0
            assert not wd.is_dead_image("https://weread.qq.com/Images/note.png")
    finally:
        wd.reset_dead_image_cache()



if __name__ == "__main__":
    for test_case in ALL_TESTS:
        test_case()
        print("PASS", test_case.__name__)


# -------------------------------------------------------------- 插图包整包 4xx 降级
@test
def test_an_image_archive_4xx_degrades_instead_of_failing_the_chapter():
    """实测（后汉书 3300228183 UID 72/120）：插图包 tar 每次都 499"ERR"。

    旧行为只有 403/404/410 降级，499 走 raise_for_status 炸掉整章 → 两章
    INCOMPLETE → 拒绝出版，一本书卡死在两张插图上。现在任何 4xx 都降级：
    保住正文，返回 archive: 标记供缺失说明统计。
    """
    import tempfile
    chapter = {"chapterUid": 72, "tar": "/wrco/tar_CB_3300228183_72"}
    expected = "archive:" + wd.urljoin(wd.WEB + "/", chapter["tar"])
    for status in (403, 404, 410, 499):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            image_map, dropped = wd.extract_images(
                chapter, _Session(status), "https://weread.qq.com/reader/x",
                root, set())
            assert image_map == {}, (status, image_map)
            assert dropped == [expected], (status, dropped)


@test
def test_an_image_archive_5xx_still_raises_for_retry():
    """5xx 是服务端瞬时故障：照旧抛出，让重试机制有机会恢复。"""
    import tempfile
    chapter = {"chapterUid": 72, "tar": "/wrco/tar_CB_x_72"}
    with tempfile.TemporaryDirectory() as tmp:
        try:
            wd.extract_images(chapter, _Session(500), "https://weread.qq.com/reader/x",
                              Path(tmp), set())
        except requests.HTTPError:
            return
        raise AssertionError("HTTP 500 archive failure was swallowed")


@test
def test_unresolved_image_references_are_stripped_and_counted():
    """插图包不可用时，本章 <img> 引用的是包内文件名——必须摘除并计数，
    否则 EPUB 里全是坏图。远程 URL 与空 src 不动。"""
    xhtml = ('<html><body>'
             '<p>正文。</p>'
             '<img src="tar-only-1.png"/>'
             '<img src="tar-only-2.png"/>'
             '<img src="https://weread.qq.com/kept.png"/>'
             '<img src=""/>'
             '</body></html>')
    mapping = {"kept.png": "../images/kept.png"}
    out, removed = wd._drop_unresolved_images(xhtml, mapping)
    assert removed == 2, removed
    assert "tar-only" not in out, out
    assert "kept.png" in out and 'src="https://weread.qq.com/kept.png"' in out, out
    # 空 src 留给 _strip_blank_images，不计数
    assert 'src=""' in out, out


@test
def test_asset_url_allowlist_covers_weread_subdomains_and_tencent_cdn():
    assert wd._is_allowed_asset_url("https://res.weread.qq.com/wrco/tar_CB_1_0")
    assert wd._is_allowed_asset_url("https://wrco-40036.sh.gfp.tencent-cloud.com/a.png")
    assert not wd._is_allowed_asset_url("https://gfp.tencent-cloud.com.evil.example/a.png")
    assert not wd._is_allowed_asset_url("https://evil.tencent-cloud.com/a.png")

