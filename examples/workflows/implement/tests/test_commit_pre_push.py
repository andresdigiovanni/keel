"""Tests for commit.pre_push: the repository's own pre-push hooks over the branch."""

from __future__ import annotations
import stat
import subprocess
from pathlib import Path
import commit


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
    return done.stdout.strip()


def make_repo(path: Path) -> Path:
    path.mkdir(parents=True)
    git("init", "-b", "main", cwd=path)
    git("config", "user.email", "t@example.com", cwd=path)
    git("config", "user.name", "T", cwd=path)
    (path / "README.md").write_text("# repo\n")
    git("add", "-A", cwd=path)
    git("commit", "-m", "init", cwd=path)
    return path


def test_the_pre_push_hooks_run_over_the_branch_and_are_recorded(tmp_path, monkeypatch):
    work = make_repo(tmp_path / "repo")
    seen = tmp_path / "args"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    pre_commit = bin_dir / "pre-commit"
    pre_commit.write_text(f'#!/bin/sh\necho "$@" > {seen}\necho "change-tests....Failed"\nexit 1\n')
    pre_commit.chmod(pre_commit.stat().st_mode | stat.S_IEXEC)
    monkeypatch.setenv("PATH", f"{bin_dir}:/usr/bin:/bin")
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    (work / ".pre-commit-config.yaml").write_text("repos: []\n")
    base = git("rev-parse", "HEAD", cwd=work)

    commit.pre_push(work, {}, base)

    assert seen.read_text().split() == ["run", "--config", ".pre-commit-config.yaml", "--hook-stage", "pre-push",
                                        "--from-ref", base, "--to-ref", "HEAD"]
    record = commit.read_json(artifacts / "checks" / "pre-push.json")
    assert (record["ok"], record["code"]) == (False, 1)
    assert any("change-tests" in problem for problem in record["problems"])


def test_without_a_hooks_config_the_pre_push_hooks_are_skipped_and_say_why(tmp_path, monkeypatch):
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))

    commit.pre_push(tmp_path, {}, "abc")

    assert commit.read_json(artifacts / "checks" / "pre-push.json") == {
        "ok": True, "ran": False, "reason": "no .pre-commit-config.yaml"}
