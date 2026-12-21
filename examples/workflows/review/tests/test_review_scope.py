"""Tests for the review-scope script: the change under review and the tree it is read in."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

import review_scope as scope


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
    return done.stdout.strip()


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    root.mkdir()
    git("init", "-b", "main", cwd=root)
    git("config", "user.email", "t@example.com", cwd=root)
    git("config", "user.name", "T", cwd=root)
    (root / "app.py").write_text("def f():\n    return 1\n")
    git("add", "-A", cwd=root)
    git("commit", "-m", "init", cwd=root)
    return root


@pytest.fixture
def artifacts(tmp_path: Path) -> Path:
    path = tmp_path / "run" / "artifacts"
    path.mkdir(parents=True)
    return path


def run(monkeypatch, capsys, workdir: Path, artifacts: Path, base: str = "", head: str = "",
        repo_input: Path | None = None):
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    monkeypatch.setenv("KEEL_WORKDIR", str(workdir))
    monkeypatch.setenv("KEEL_INPUT_BASE", base)
    monkeypatch.setenv("KEEL_INPUT_HEAD", head)
    monkeypatch.setenv("KEEL_INPUT_REPO", "" if repo_input is None else str(repo_input))
    with pytest.raises(SystemExit) as caught:
        scope.main()
    return caught.value.code, json.loads(capsys.readouterr().out)


def feature_branch(repo: Path) -> str:
    """A `feature` branch one commit over main, the checkout back on main."""
    git("switch", "-q", "-c", "feature", cwd=repo)
    (repo / "app.py").write_text("def f():\n    return 2\n")
    git("commit", "-qam", "feature", cwd=repo)
    git("switch", "-q", "main", cwd=repo)
    return git("rev-parse", "feature", cwd=repo)


# the working tree


def test_an_uncommitted_change_is_reviewed_in_a_copy_against_head(repo, artifacts, temp, monkeypatch, capsys):
    (repo / "app.py").write_text("def f():\n    return 3\n")
    code, out = run(monkeypatch, capsys, repo / ".", artifacts)
    assert code == 0 and out["repo"] == str(repo)
    tree = Path(out["dir"])
    assert tree.parent == temp and tree.name.startswith("keel-review-")
    assert (tree / "code" / "app.py").read_text() == "def f():\n    return 3\n"
    assert not (tree / "code" / ".git").exists()
    assert (tree / "change.patch").read_text().strip() == git("diff", "HEAD", cwd=repo).strip()
    assert (tree / "untracked.txt").read_text() == ""


def test_a_run_from_a_subdirectory_reviews_the_whole_repository(repo, artifacts, temp, monkeypatch, capsys):
    (repo / "pkg").mkdir()
    (repo / "pkg" / "new.py").write_text("x = 1\n")
    code, out = run(monkeypatch, capsys, repo / "pkg", artifacts)
    tree = Path(out["dir"])
    assert (code, out["repo"]) == (0, str(repo))
    assert (tree.parent, tree.name.startswith("keel-review-")) == (temp, True)
    assert (tree / "code" / "pkg" / "new.py").read_text() == "x = 1\n"
    assert (tree / "untracked.txt").read_text() == "pkg/new.py"


def test_an_untracked_file_alone_is_a_change(repo, artifacts, monkeypatch, capsys):
    (repo / "new.py").write_text("x = 1\n")
    code, _ = run(monkeypatch, capsys, repo, artifacts)
    assert code == 0


def test_a_clean_working_tree_has_nothing_to_review(repo, artifacts, monkeypatch, capsys):
    code, out = run(monkeypatch, capsys, repo, artifacts)
    assert code == 10
    assert out == {"output": "", "dir": "", "repo": "", "base": "", "head": "",
                   "change": "", "untracked": "", "reason": "no change against HEAD"}


def test_only_tool_caches_untracked_is_nothing_to_review(repo, artifacts, monkeypatch, capsys):
    (repo / "__pycache__").mkdir()
    (repo / "__pycache__" / "app.cpython-312.pyc").write_bytes(b"\0")
    code, _ = run(monkeypatch, capsys, repo, artifacts)
    assert code == 10


def test_only_an_editable_installs_egg_info_untracked_is_nothing_to_review(
    repo, artifacts, monkeypatch, capsys
):
    (repo / "src" / "app.egg-info").mkdir(parents=True)
    (repo / "src" / "app.egg-info" / "PKG-INFO").write_text("Name: app\n")
    code, _ = run(monkeypatch, capsys, repo, artifacts)
    assert code == 10


def test_a_named_base_takes_in_its_commits_as_well(repo, artifacts, monkeypatch, capsys):
    start = git("rev-parse", "HEAD", cwd=repo)
    (repo / "app.py").write_text("def f():\n    return 4\n")
    git("commit", "-qam", "more", cwd=repo)
    code, out = run(monkeypatch, capsys, repo, artifacts, base=start)
    assert (code, out["base"]) == (0, start)


# a head: what a branch adds over its merge base with base


def test_a_head_is_reviewed_in_a_copy_of_its_files_diffed_against_the_merge_base(
    repo, artifacts, temp, monkeypatch, capsys
):
    head = feature_branch(repo)
    (repo / "app.py").write_text("def f():\n    return 9\n")
    git("commit", "-qam", "main moved on", cwd=repo)
    merge_base = git("merge-base", "main", "feature", cwd=repo)

    code, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="feature")

    tree = Path(out["dir"])
    assert code == 0
    assert (tree.parent, tree.name.startswith("keel-review-")) == (temp, True)
    assert out["base"] == merge_base and out["head"] == head and out["reason"] == ""
    assert list(artifacts.iterdir()) == []
    assert (tree / "code" / "app.py").read_text() == "def f():\n    return 2\n"
    assert not (tree / "code" / ".git").exists()
    assert Path(out["change"]).read_text().strip() == git("diff", merge_base, head, cwd=repo).strip()


def test_a_head_review_leaves_the_repository_and_its_checkout_untouched(repo, artifacts, monkeypatch, capsys):
    feature_branch(repo)
    (repo / "wip.py").write_text("y = 2\n")
    before = (git("rev-parse", "HEAD", cwd=repo), git("status", "--porcelain", cwd=repo),
              git("worktree", "list", "--porcelain", cwd=repo), git("branch", "--show-current", cwd=repo))

    run(monkeypatch, capsys, repo, artifacts, base="main", head="feature")

    assert (git("rev-parse", "HEAD", cwd=repo), git("status", "--porcelain", cwd=repo),
            git("worktree", "list", "--porcelain", cwd=repo), git("branch", "--show-current", cwd=repo)) == before


def test_a_head_copy_needs_no_clone_and_survives_a_gc_of_the_repository(repo, artifacts, monkeypatch, capsys):
    head = feature_branch(repo)
    _, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="feature")
    git("branch", "-qD", "feature", cwd=repo)
    git("reflog", "expire", "--expire=now", "--all", cwd=repo)
    git("gc", "--quiet", "--prune=now", cwd=repo)

    tree = Path(out["dir"])
    assert (tree / "code" / "app.py").read_text() == "def f():\n    return 2\n"
    assert Path(out["change"]).is_file()


def test_a_head_only_a_remote_tracking_ref_names_is_reviewed(repo, artifacts, monkeypatch, capsys):
    head = feature_branch(repo)
    git("update-ref", "refs/remotes/origin/feature", head, cwd=repo)
    git("branch", "-qD", "feature", cwd=repo)
    code, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="origin/feature")
    assert (code, out["head"]) == (0, head)
    assert (Path(out["dir"]) / "code" / "app.py").read_text() == "def f():\n    return 2\n"


def test_a_head_with_nothing_over_base_has_nothing_to_review(repo, artifacts, temp, monkeypatch, capsys):
    git("branch", "same", cwd=repo)
    code, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="same")
    assert code == 10
    assert out["reason"] == "same adds nothing over main"
    assert list(temp.iterdir()) == []


def test_the_empty_tree_as_base_reviews_every_file_the_head_has(
    repo, artifacts, temp, monkeypatch, capsys
):
    empty = git("hash-object", "-t", "tree", "/dev/null", cwd=repo)
    head = git("rev-parse", "HEAD", cwd=repo)

    code, out = run(monkeypatch, capsys, repo, artifacts, base=empty, head="HEAD")

    tree = Path(out["dir"])
    assert code == 0 and (out["base"], out["head"]) == (empty, head)
    assert (tree / "code" / "app.py").is_file()
    assert "app.py" in Path(out["change"]).read_text()


def test_a_head_with_no_history_in_common_with_base_says_so(repo, artifacts, monkeypatch, capsys):
    git("switch", "-q", "--orphan", "other", cwd=repo)
    (repo / "b.py").write_text("y = 1\n")
    git("add", "-A", cwd=repo)
    git("commit", "-qm", "other", cwd=repo)
    git("switch", "-q", "main", cwd=repo)
    code, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="other")
    assert code == 2
    assert out["reason"] == "no common ancestor between main and other"


# git failures


def test_an_unknown_head_exits_2_with_gits_error(repo, artifacts, monkeypatch, capsys):
    code, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="nope")
    assert code == 2
    assert out["dir"] == "" and "nope" in out["reason"]


def test_an_unknown_base_exits_2(repo, artifacts, monkeypatch, capsys):
    code, out = run(monkeypatch, capsys, repo, artifacts, base="nope")
    assert code == 2 and "nope" in out["reason"]


def test_a_workdir_outside_git_exits_2(tmp_path, artifacts, monkeypatch, capsys):
    plain = tmp_path / "plain"
    plain.mkdir()
    code, _ = run(monkeypatch, capsys, plain, artifacts)
    assert code == 2


# the repository review-resolve names


def test_a_repo_input_reads_that_repository_not_the_working_directory(repo, artifacts, temp, monkeypatch, capsys):
    (repo / "app.py").write_text("def f():\n    return 3\n")
    elsewhere = artifacts.parent / "elsewhere"
    elsewhere.mkdir()
    code, out = run(monkeypatch, capsys, elsewhere, artifacts, repo_input=repo)
    assert code == 0 and out["repo"] == str(repo)
    tree = Path(out["dir"])
    assert (tree / "code" / "app.py").read_text() == "def f():\n    return 3\n"


def test_a_repo_input_that_is_no_repository_exits_2_with_the_error(repo, tmp_path, monkeypatch, capsys):
    plain = tmp_path / "plain"
    plain.mkdir()
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    code, out = run(monkeypatch, capsys, plain, artifacts, repo_input=plain)
    assert code == 2 and "not a git repository" in out["reason"]


def test_a_missing_repo_input_exits_2_with_the_error(repo, tmp_path, monkeypatch, capsys):
    code, out = run(monkeypatch, capsys, tmp_path, tmp_path / "run" / "artifacts",
                    repo_input=tmp_path / "gone")
    assert code == 2 and "gone" in out["reason"]


# git failures the freeze must not swallow


def test_a_repository_that_cannot_be_read_exits_2_with_gits_error_not_a_clean_review(
    repo, artifacts, temp, monkeypatch, capsys
):
    (repo / "app.py").write_text("def f():\n    return 3\n")
    blob = git("rev-parse", "HEAD:app.py", cwd=repo)
    (repo / ".git" / "objects" / blob[:2] / blob[2:]).unlink()
    code, out = run(monkeypatch, capsys, repo, artifacts)
    assert code == 2
    assert "no change against HEAD" != out["reason"]
    assert list(temp.iterdir()) == []


def test_an_unknown_base_with_a_head_set_exits_2_with_gits_error(repo, artifacts, monkeypatch, capsys):
    feature_branch(repo)
    code, out = run(monkeypatch, capsys, repo, artifacts, base="nope", head="feature")
    assert code == 2 and "nope" in out["reason"]
    assert "no common ancestor" not in out["reason"]


def test_an_absolute_symlink_in_the_head_tree_exits_2_not_a_traceback(repo, artifacts, temp, monkeypatch, capsys):
    head = feature_branch(repo)
    git("switch", "-q", "feature", cwd=repo)
    (repo / "link.py").symlink_to("/etc/passwd")
    git("add", "-A", cwd=repo)
    git("commit", "-qm", "absolute symlink", cwd=repo)
    git("switch", "-q", "main", cwd=repo)
    code, out = run(monkeypatch, capsys, repo, artifacts, base="main", head="feature")
    assert code == 2
    assert "could not be extracted" in out["reason"]
    assert list(temp.iterdir()) == []


def test_the_empty_tree_base_works_on_a_sha256_repository(tmp_path, artifacts, temp, monkeypatch, capsys):
    repo = tmp_path / "sha256"
    repo.mkdir()
    git("init", "-q", "-b", "main", "--object-format=sha256", cwd=repo)
    git("config", "user.email", "t@example.com", cwd=repo)
    git("config", "user.name", "T", cwd=repo)
    (repo / "app.py").write_text("def f():\n    return 1\n")
    git("add", "-A", cwd=repo)
    git("commit", "-qm", "init", cwd=repo)
    empty = git("hash-object", "-t", "tree", "/dev/null", cwd=repo)
    head = git("rev-parse", "HEAD", cwd=repo)

    code, out = run(monkeypatch, capsys, repo, artifacts, base=empty, head="HEAD")

    assert code == 0 and (out["base"], out["head"]) == (empty, head)
    assert (Path(out["dir"]) / "code" / "app.py").is_file()
    assert "app.py" in Path(out["change"]).read_text()


def test_untracked_lists_only_what_the_copy_holds(repo, artifacts, temp, monkeypatch, capsys):
    (repo / ".venv" / "bin").mkdir(parents=True)
    (repo / ".venv" / "bin" / "py").write_text("#!/bin/sh\n")
    (repo / "new.py").write_text("x = 1\n")
    code, out = run(monkeypatch, capsys, repo, artifacts)
    assert code == 0
    listed = [line for line in Path(out["untracked"]).read_text().splitlines() if line]
    assert listed == ["new.py"]
    for name in listed:
        assert (Path(out["dir"]) / "code" / name).is_file()
