"""Tests for the pre-commit helpers verify runs the repository's hooks with."""

from __future__ import annotations
import verify


def test_failing_hook_ids_are_read_from_pre_commit_s_output():
    output = (
        "ruff.....................................................................Passed\n"
        "pytest-config............................................................Failed\n"
        "- hook id: pytest-config\n- exit code: 1\n\n[tool.pytest] lacks --strict-markers\n"
        "gitleaks.................................................................Failed\n"
        "- hook id: gitleaks\n- exit code: 1\n"
    )
    assert verify.failing_hooks(output) == {"pytest-config", "gitleaks"}


def test_without_pre_commit_on_path_it_runs_through_uvx(monkeypatch):
    monkeypatch.setattr(verify.shutil, "which", lambda _name: None)

    assert verify.pre_commit() == ["uvx", "pre-commit"]
