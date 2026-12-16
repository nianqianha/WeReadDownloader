"""Run the real callbacks without a display, account or worker process.

The four dropdown rows are not degrees of one switch: 「注释和想法」 collects notes
and thoughts into the book's end appendix (the form the reference EPUB uses),
「注释」 collects only the notes, 「想法」 only the thoughts, 「纯正文」 asks for
neither. This file pins the exact worker arguments each row produces, and that
the appendix flags reach only the export that writes a book -- the first-chapter
probe has nothing to append to.
"""
import ast
from pathlib import Path
from types import MethodType, SimpleNamespace
import unittest


class DesktopAnnotationModesTests(unittest.TestCase):
    def setUp(self):
        path = Path(__file__).resolve().parents[1] / "src/weread/desktop_app.py"
        tree = ast.parse(path.read_text(encoding="utf-8"))
        app = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "DesktopApp")
        methods = [n for n in app.body if isinstance(n, ast.FunctionDef)
                   and n.name in ("probe", "export", "_start_one", "_queue_args",
                                  "_annotation_mode", "_annotation_flags",
                                  "_translation_mode", "_underline_marks")]
        # The mode table is module-level, so exec of the methods alone would not see
        # it. Pull the class and the two assignments in too rather than importing
        # desktop_app (which drags in customtkinter).
        mode_class = next(n for n in tree.body if isinstance(n, ast.ClassDef)
                          and n.name == "_AnnotationMode")
        mode_tables = [n for n in tree.body if isinstance(n, ast.Assign)
                       and any(getattr(t, "id", "") in ("_ANNOTATION_MODES",
                                                        "_DEFAULT_ANNOTATION_MODE",
                                                        "_TRANSLATION_MODES",
                                                        "_DEFAULT_TRANSLATION",
                                                        "WORKER_JOBS")
                               for t in n.targets)]
        # The real module starts with `from __future__ import annotations`; the
        # extracted snippet needs it too, or `str | None` in a signature is
        # evaluated at definition time and blows up on Python 3.9.
        future = ast.ImportFrom(module="__future__",
                                names=[ast.alias(name="annotations", asname=None)],
                                level=0)
        nodes = [future, mode_class] + mode_tables + methods
        namespace = {}
        exec(compile(ast.fix_missing_locations(ast.Module(body=nodes, type_ignores=[])),
                     str(path), "exec"), namespace)
        self.starts = []
        self.confirmations = []
        self.app = SimpleNamespace(
            selected_id="123", selected_title="Synthetic book", selected_author="Test",
            _is_busy=lambda: False, status=SimpleNamespace(set=lambda value: None),
            progress=SimpleNamespace(set=lambda value: None),
            _start_worker=lambda *args: self.starts.append(args) or True,
            _ask=lambda *args: self.confirmations.append(args) or True,
        )
        self.app._start_one = MethodType(namespace["_start_one"], self.app)
        self.app._queue_args = MethodType(namespace["_queue_args"], self.app)
        self.app._annotation_mode = MethodType(namespace["_annotation_mode"], self.app)
        self.app._annotation_flags = MethodType(namespace["_annotation_flags"], self.app)
        # _queue_args 现在也下发译文档位，同样按需绑定；这个子命名空间没有
        # 真实实例的控件，少了它导出会在参数拼装处 AttributeError。
        self.app._translation_mode = MethodType(namespace["_translation_mode"], self.app)
        self.app._underline_marks = MethodType(namespace["_underline_marks"], self.app)
        # 「划线」勾选框：子命名空间没有真实控件，默认按勾选（保留划线）对待；
        # 旧版本没有这个属性时 _underline_marks 的 hasattr 兜底也是 True。
        self.app.underline_var = SimpleNamespace(get=lambda: True)
        self.methods = namespace

    def test_each_displayed_mode_reaches_both_callbacks_with_correct_flags(self):
        rows = (
            ("注释和想法", [], "both"),
            ("注释", ["--no-thoughts"], "notes"),
            ("想法", [], "thoughts"),
            ("纯正文", ["--no-annotations"], None),
        )
        for label, flags, scope in rows:
            for action in ("probe", "export"):
                with self.subTest(label=label, action=action):
                    self.app.annotations_var = SimpleNamespace(get=lambda label=label: label)
                    self.starts.clear()
                    self.confirmations.clear()
                    self.methods[action](self.app)
                    self.assertEqual(len(self.starts), 1)
                    arguments = self.starts[0][0]
                    self.assertEqual([a for a in arguments if a.startswith("--no-")], flags)
                    wants_appendix = scope is not None and action == "export"
                    self.assertEqual("--unified-appendix" in arguments,
                                     wants_appendix, arguments)
                    if wants_appendix:
                        i = arguments.index("--appendix-scope")
                        self.assertEqual(arguments[i + 1], scope, arguments)
                    else:
                        self.assertNotIn("--appendix-scope", arguments)
                    self.assertIn("123", arguments)
                    if action == "export":
                        self.assertEqual(len(self.confirmations), 1)

    def test_every_translation_row_reaches_the_worker(self):
        """译文档位必须显式下发：worker 的默认值不能替用户做决定。"""
        for label, value, _hint in self.methods["_TRANSLATION_MODES"]:
            with self.subTest(label=label):
                self.app.annotations_var = SimpleNamespace(get=lambda: "注释和想法")
                self.app.translation_var = SimpleNamespace(get=lambda label=label: label)
                self.starts.clear()
                self.methods["export"](self.app)
                arguments = self.starts[0][0]
                index = arguments.index("--translation")
                self.assertEqual(arguments[index + 1], value, arguments)

    def test_the_default_row_is_the_unified_appendix(self):
        """默认档必须是「注释和想法」——用户要的正是这本书的形态。"""
        self.assertEqual(self.methods["_DEFAULT_ANNOTATION_MODE"].label, "注释和想法")

    def test_an_unknown_label_falls_back_instead_of_raising(self):
        """旧版本留下的标签不能让导出崩掉（W3 就是这么坏的）。"""
        self.app.annotations_var = SimpleNamespace(get=lambda: "both")
        mode = self.app._annotation_mode()
        self.assertEqual(mode.label, "注释和想法")
        self.assertIn("--unified-appendix", self.app._annotation_flags(appendix=True))
        self.assertNotIn("--unified-appendix", self.app._annotation_flags(appendix=False))

    def test_the_underline_checkbox_reaches_the_worker(self):
        """划线勾选框与标注方式正交：关掉就下发 --no-underline-marks（issue #93）。"""
        for checked, expected in ((True, False), (False, True)):
            for label in ("注释和想法", "想法", "注释", "纯正文"):
                with self.subTest(checked=checked, label=label):
                    self.app.annotations_var = SimpleNamespace(
                        get=lambda label=label: label)
                    self.app.underline_var = SimpleNamespace(
                        get=lambda checked=checked: checked)
                    self.starts.clear()
                    self.confirmations.clear()
                    self.methods["export"](self.app)
                    arguments = self.starts[0][0]
                    self.assertEqual("--no-underline-marks" in arguments, expected,
                                     arguments)

    def test_the_confirmation_names_the_underline_choice(self):
        """确认框必须复述划线的取舍，与标注、译文同等待遇。"""
        self.app.annotations_var = SimpleNamespace(get=lambda: "注释和想法")
        self.app.underline_var = SimpleNamespace(get=lambda: False)
        self.confirmations.clear()
        self.methods["export"](self.app)
        text = self.confirmations[0][2]
        self.assertIn("划线：不导出", text)
        self.app.underline_var = SimpleNamespace(get=lambda: True)
        self.confirmations.clear()
        self.methods["export"](self.app)
        self.assertIn("划线：画进正文", self.confirmations[0][2])


if __name__ == "__main__":
    unittest.main()
