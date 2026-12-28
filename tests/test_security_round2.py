# -*- coding: utf-8 -*-
"""Regression tests for the second security-hardening round."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "src" / "weread"))

import first_run  # noqa: E402


def test_first_run_write_uses_unique_temp_and_leaves_none(tmp_path):
    settings = tmp_path / "weread-live-settings.lua"
    first_run.write_settings(settings, "wrk-fake-0000000000000000")
    assert settings.is_file()
    assert "wrk-fake-0000000000000000" in settings.read_text(encoding="utf-8")
    assert not [p for p in tmp_path.iterdir() if p != settings]


def test_privacy_gate_only_whitelists_reviewed_fixture_hashes():
    import privacy_gate as pg
    assert pg._is_test_stub('api_key = "wrk-fake-readiness"')
    # Common placeholder words are not enough; only exact reviewed values pass.
    # Build the non-allowlisted fixtures without a literal pattern so this test
    # file itself stays clean under the privacy gate.
    assert not pg._is_test_stub("wrk-" + "test-but-not-reviewed")
    assert not pg._is_test_stub("wrk-" + "AbCdEfGhIjKlMnOp")
    assert not pg._is_test_stub("wr_" + "skey=Zm9vYmFyYmF6cXV4")


def test_privacy_gate_vendored_paths_are_root_anchored():
    import privacy_gate as pg
    assert pg._is_vendored_path("node_modules/pkg/a.js")
    assert pg._is_vendored_path("packaging/_internal/lib.py")
    assert not pg._is_vendored_path("src/build/foo.rs")
    assert not pg._is_vendored_path("dist/foo.py")
    assert not pg._is_vendored_path("debug_settings.py")
    assert not pg._is_vendored_path("release-notes.md")
