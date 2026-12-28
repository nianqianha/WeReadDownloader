# -*- coding: utf-8 -*-
"""Regression tests for WD security-hardening fixes (2026-12-28)."""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src" / "weread"))

import first_run  # noqa: E402


def test_cookie_names_are_quoted_against_lua_injection():
    bad_key = 'wr"] = "x"; os.execute("calc") --' + chr(10) + 'next'
    text = first_run.build_settings_lua("wrk-fake-0000000000000000", cookies={bad_key: "value"})
    start = text.index("return ")
    parsed = first_run._settings_literal(text[start + len("return "):])
    assert parsed["cookies"][bad_key] == "value"
    assert parsed["api_key"] == "wrk-fake-0000000000000000"
