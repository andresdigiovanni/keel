"""Tests for resolve: the target text as a repository, a base and a head."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

import resolve

EMPTY_TREE = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
    return done.stdout.strip()


@pytest.fixture()
def repo(tmp_path) -> Path:
    """A repository on `main` with a `feature` branch one commit ahead."""
    path = tmp_path / "repo"
    path.mkdir()
    git("init", "-q", "-b", "main", cwd=path)
    git("config", "user.email", "t@example.com", cwd=path)
    git("config", "user.name", "T", cwd=path)
    (path / "a.py").write_text("x = 1\n")
    git("add", "-A", cwd=path)
    git("commit", "-q", "-m", "init", cwd=path)
    git("checkout", "-q", "-b", "feature", cwd=path)
    (path / "a.py").write_text("x = 2\n")
    git("commit", "-q", "-am", "feature", cwd=path)
    git("checkout", "-q", "main", cwd=path)
    return path


def run(target: str, launch: Path, artifacts: Path, allow_all: bool = False) -> dict:
    return resolve.resolve(target, launch, artifacts, allow_all)


def test_a_path_is_its_uncommitted_change(repo, tmp_path):
    nested = repo / "pkg"
    nested.mkdir()

    assert run(str(nested), tmp_path, tmp_path / "art") == {
        "repo": str(repo), "base": "HEAD", "head": "", "reason": ""}


def test_a_relative_path_is_read_from_the_launch_directory(repo, tmp_path):
    assert run("repo", tmp_path, tmp_path / "art")["repo"] == str(repo)


def test_a_bare_range_is_read_in_the_launch_repository(repo, tmp_path):
    assert run("main..feature", repo, tmp_path / "art") == {
        "repo": str(repo), "base": "main", "head": "feature", "reason": ""}


def test_three_dots_read_as_a_range_too(repo, tmp_path):
    result = run("main...feature", repo, tmp_path / "art")

    assert (result["base"], result["head"]) == ("main", "feature")


def test_a_path_with_a_range_reads_the_range_in_that_repository(repo, tmp_path):
    result = run(f"{repo}#main..feature", tmp_path, tmp_path / "art")

    assert (result["repo"], result["base"], result["head"]) == (str(repo), "main", "feature")


def test_a_range_alone_after_a_hash_is_in_the_launch_repository(repo, tmp_path):
    assert run("#main..feature", repo, tmp_path / "art")["head"] == "feature"


def test_all_is_the_whole_repository_against_the_empty_tree_where_allowed(repo, tmp_path):
    assert run(f"{repo}#all", tmp_path, tmp_path / "art", allow_all=True) == {
        "repo": str(repo), "base": EMPTY_TREE, "head": "HEAD", "reason": ""}


def test_all_is_blocked_where_not_allowed(repo, tmp_path):
    with pytest.raises(resolve.Blocked, match="whole repository"):
        run(f"{repo}#all", tmp_path, tmp_path / "art")


def test_an_unknown_ref_is_blocked_with_git_s_error(repo, tmp_path):
    with pytest.raises(resolve.Blocked, match="rev-parse"):
        run("main..nowhere", repo, tmp_path / "art")


def test_a_missing_path_is_blocked(tmp_path):
    with pytest.raises(resolve.Blocked, match="no such path"):
        run(str(tmp_path / "gone"), tmp_path, tmp_path / "art")


def test_a_path_that_is_no_repository_is_blocked(tmp_path, monkeypatch):
    plain = tmp_path / "plain"
    plain.mkdir()
    monkeypatch.setenv("GIT_CEILING_DIRECTORIES", str(tmp_path))

    with pytest.raises(resolve.Blocked, match="rev-parse"):
        run(str(plain), tmp_path, tmp_path / "art")


def test_text_that_is_no_range_is_blocked(repo, tmp_path):
    with pytest.raises(resolve.Blocked, match="no range"):
        run(f"{repo}#feature", tmp_path, tmp_path / "art")


def test_a_url_is_cloned_read_only_and_its_branches_read_as_origin(repo, tmp_path):
    artifacts = tmp_path / "art"

    result = run(f"file://{repo}#main..feature", tmp_path, artifacts)

    clone = artifacts / "repo"
    assert result == {"repo": str(clone), "base": "origin/main", "head": "origin/feature", "reason": ""}
    assert git("remote", "get-url", "--push", "origin", cwd=clone) == "no-push"


def test_a_url_alone_is_its_whole_repository_where_allowed(repo, tmp_path):
    result = run(f"file://{repo}", tmp_path, tmp_path / "art", allow_all=True)

    assert (result["base"], result["head"]) == (EMPTY_TREE, "HEAD")


def test_a_url_alone_is_blocked_where_a_whole_repository_is_not_allowed(repo, tmp_path):
    with pytest.raises(resolve.Blocked, match="whole repository"):
        run(f"file://{repo}", tmp_path, tmp_path / "art")


def test_a_second_resolve_of_the_same_url_reuses_the_clone(repo, tmp_path):
    artifacts = tmp_path / "art"
    run(f"file://{repo}#main..feature", tmp_path, artifacts)

    assert run(f"file://{repo}#main..feature", tmp_path, artifacts)["repo"] == str(artifacts / "repo")


def test_the_command_prints_blocked_with_the_reason_and_exits_10(tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("KEEL_INPUT_TARGET", str(tmp_path / "gone"))
    monkeypatch.setenv("KEEL_WORKDIR", str(tmp_path))
    monkeypatch.setenv("KEEL_ARTIFACTS", str(tmp_path / "art"))

    with pytest.raises(SystemExit) as caught:
        resolve.main()

    assert caught.value.code == 10
    out = json.loads(capsys.readouterr().out)
    assert (out["repo"], out["base"], out["head"]) == ("", "", "")
    assert "no such path" in out["reason"]


def test_the_command_reads_allow_all(repo, tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("KEEL_INPUT_TARGET", f"{repo}#all")
    monkeypatch.setenv("KEEL_INPUT_ALLOW_ALL", "true")
    monkeypatch.setenv("KEEL_WORKDIR", str(tmp_path))
    monkeypatch.setenv("KEEL_ARTIFACTS", str(tmp_path / "art"))

    with pytest.raises(SystemExit) as caught:
        resolve.main()

    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out)["base"] == EMPTY_TREE
