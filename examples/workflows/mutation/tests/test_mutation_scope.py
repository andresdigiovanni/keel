"""Tests for the mutation-scope script: the changed Python files, and the copy mutmut runs in."""

from __future__ import annotations

import json
import subprocess
import tempfile
from pathlib import Path

import pytest

import mutation_scope as scope


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
    return done.stdout.strip()


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    (root / "src").mkdir(parents=True)
    git("init", "-b", "main", cwd=root)
    git("config", "user.email", "t@example.com", cwd=root)
    git("config", "user.name", "T", cwd=root)
    (root / "src" / "core.py").write_text("def f(a):\n    return a\n")
    (root / "README.md").write_text("# repo\n")
    git("add", "-A", cwd=root)
    git("commit", "-qm", "init", cwd=root)
    return root


def run(repo: Path, tmp_path: Path, monkeypatch, capsys, base: str = "", head: str = "",
        workdir: Path | None = None, repo_input: Path | None = None):
    """`workdir` overrides KEEL_WORKDIR; `repo_input` sets KEEL_INPUT_REPO, which wins over it."""
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True, exist_ok=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    monkeypatch.setenv("KEEL_WORKDIR", str(workdir or repo))
    monkeypatch.setenv("KEEL_INPUT_BASE", base)
    monkeypatch.setenv("KEEL_INPUT_HEAD", head)
    monkeypatch.setenv("KEEL_INPUT_REPO", "" if repo_input is None else str(repo_input))
    with pytest.raises(SystemExit) as caught:
        scope.main()
    return caught.value.code, json.loads(capsys.readouterr().out)


def test_a_repo_input_reads_that_repository_not_the_working_directory(repo, tmp_path, monkeypatch, capsys):
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    (repo / "src" / "core.py").write_text("def f(a):\n    return a + 1\n")
    code, out = run(repo, tmp_path, monkeypatch, capsys, workdir=elsewhere, repo_input=repo)
    assert code == 0 and out["repo"] == str(repo)
    assert out["files"] == ["src/core.py"]


def test_a_repo_input_that_is_no_repository_exits_2_with_gits_error(repo, tmp_path, monkeypatch, capsys):
    not_a_repo = tmp_path / "plain"
    not_a_repo.mkdir()
    code, out = run(repo, tmp_path, monkeypatch, capsys, repo_input=not_a_repo)
    assert code == 2 and "not a git repository" in out["reason"]


def test_a_repo_input_that_is_no_repository_path_exits_2_with_the_error(repo, tmp_path, monkeypatch, capsys):
    code, out = run(repo, tmp_path, monkeypatch, capsys, repo_input=tmp_path / "gone")
    assert code == 2 and "gone" in out["reason"]


def test_a_repo_input_that_cannot_be_copied_exits_2_with_the_error(repo, tmp_path, monkeypatch, capsys):
    (repo / "src" / "core.py").write_text("def f(a):\n    return a + 1\n")
    (repo / "src" / "secret.py").write_text("x = 1\n")
    (repo / "src" / "secret.py").chmod(0)
    try:
        code, out = run(repo, tmp_path, monkeypatch, capsys, repo_input=repo)
        assert code == 2 and "Permission denied" in out["reason"]
    finally:
        (repo / "src" / "secret.py").chmod(0o644)


def test_a_repo_input_inside_the_repository_scopes_the_whole_repository(repo, tmp_path, monkeypatch, capsys):
    (repo / "src" / "core.py").write_text("def f(a):\n    return a + 1\n")
    code, out = run(repo, tmp_path, monkeypatch, capsys, repo_input=repo / "src")
    assert code == 0 and out["repo"] == str(repo)
    assert out["files"] == ["src/core.py"]


def test_a_changed_python_file_is_copied_with_the_working_tree_into_a_temporary_directory(
    repo, tmp_path, temp, monkeypatch, capsys
):
    (repo / "src" / "core.py").write_text("def f(a):\n    return a + 1\n")
    (repo / ".venv").mkdir()
    (repo / ".venv" / "marker").write_text("x")

    code, out = run(repo, tmp_path, monkeypatch, capsys)

    copy = Path(out["dir"])
    assert code == 0
    assert out == {"output": str(copy.parent), "dir": str(copy), "repo": str(repo),
                   "base": git("rev-parse", "HEAD", cwd=repo), "files": ["src/core.py"], "reason": ""}
    assert (copy.name, copy.parent.parent, copy.parent.name.startswith("mutation-")) == ("code", temp, True)
    assert "a + 1" in (copy / "src" / "core.py").read_text()
    assert not (copy / ".venv").exists() and not (copy / ".git").exists()


def test_an_untracked_python_file_is_part_of_the_change(repo, tmp_path, monkeypatch, capsys):
    (repo / "src" / "new.py").write_text("def g(b):\n    return b\n")
    code, out = run(repo, tmp_path, monkeypatch, capsys)
    assert (code, out["files"]) == (0, ["src/new.py"])


def test_tests_deleted_files_and_other_languages_are_left_out(repo, tmp_path, temp, monkeypatch, capsys):
    (repo / "tests").mkdir()
    (repo / "tests" / "test_core.py").write_text("def test_f():\n    pass\n")
    (repo / "src" / "core_test.py").write_text("x = 1\n")
    (repo / "README.md").write_text("# changed\n")
    git("rm", "-q", "src/core.py", cwd=repo)

    code, out = run(repo, tmp_path, monkeypatch, capsys)

    assert code == 10
    assert out == {"output": "", "dir": "", "repo": str(repo), "base": "", "files": [],
                   "reason": "the change touches no Python file outside the tests"}
    assert list(temp.iterdir()) == []


def test_a_head_is_compared_with_its_merge_base_and_copied_from_git(repo, tmp_path, monkeypatch, capsys):
    git("switch", "-q", "-c", "feature", cwd=repo)
    (repo / "src" / "core.py").write_text("def f(a):\n    return a * 2\n")
    git("commit", "-qam", "feature", cwd=repo)
    git("switch", "-q", "main", cwd=repo)
    (repo / "src" / "other.py").write_text("def h(c):\n    return c\n")
    git("add", "-A", cwd=repo)
    git("commit", "-qm", "main moved on", cwd=repo)
    (repo / "src" / "wip.py").write_text("y = 1\n")
    merge_base = git("merge-base", "main", "feature", cwd=repo)

    code, out = run(repo, tmp_path, monkeypatch, capsys, base="main", head="feature")

    copy = Path(out["dir"])
    assert (code, out["base"], out["files"]) == (0, merge_base, ["src/core.py"])
    assert "a * 2" in (copy / "src" / "core.py").read_text()
    assert not (copy / "src" / "other.py").exists() and not (copy / "src" / "wip.py").exists()
    assert git("status", "--porcelain", cwd=repo) == "?? src/wip.py"
    assert git("branch", "--show-current", cwd=repo) == "main"


def test_an_unknown_ref_exits_2_with_gits_error(repo, tmp_path, monkeypatch, capsys):
    code, out = run(repo, tmp_path, monkeypatch, capsys, base="nope")
    assert code == 2 and "nope" in out["reason"]


def test_no_history_in_common_says_so(repo, tmp_path, monkeypatch, capsys):
    git("switch", "-q", "--orphan", "other", cwd=repo)
    (repo / "b.py").write_text("y = 1\n")
    git("add", "-A", cwd=repo)
    git("commit", "-qm", "other", cwd=repo)
    git("switch", "-q", "main", cwd=repo)
    code, out = run(repo, tmp_path, monkeypatch, capsys, base="main", head="other")
    assert (code, out["reason"]) == (2, "no common ancestor between main and other")


def test_a_package_named_mutants_is_scoped_and_copied_like_any_other(repo, tmp_path, monkeypatch, capsys):
    (repo / "src" / "mutants").mkdir()
    (repo / "src" / "mutants" / "rules.py").write_text("def r(x):\n    return x\n")

    code, out = run(repo, tmp_path, monkeypatch, capsys)

    assert (code, out["files"]) == (0, ["src/mutants/rules.py"])
    assert (Path(out["dir"]) / "src" / "mutants" / "rules.py").is_file()
