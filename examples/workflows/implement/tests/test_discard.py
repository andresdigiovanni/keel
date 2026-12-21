"""Tests for the discard node."""

from __future__ import annotations
import json
import subprocess
from pathlib import Path
import pytest
import discard


def write_json(path: Path, obj) -> None:
    """Write `obj` as JSON to `path`, creating parent directories."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as stream:
        json.dump(obj, stream, indent=2)
        stream.write("\n")


def git(*args: str, cwd: Path | None = None) -> str:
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


def facts(work: Path, **override) -> dict:
    """A minimal facts.json for `work`, with any key overridden."""
    result = {
        "root": str(work),
        "default_branch": "main",
        "branch": "feat/demo-change",
        "setup_cmd": "",
        "test_cmd": "",
    }
    result.update(override)
    return result


@pytest.fixture()
def artifacts(tmp_path, monkeypatch):
    target = tmp_path / "run" / "artifacts"
    monkeypatch.setenv("KEEL_ARTIFACTS", str(target))
    target.mkdir(parents=True)
    return target


def a_worktree(tmp_path) -> tuple[Path, Path]:
    work = make_repo(tmp_path / "repo")
    target = tmp_path / "home" / "worktrees" / "run-1"
    git("worktree", "add", "-b", "feat/x", str(target), cwd=work)
    return work, target


def test_discard_removes_a_clean_worktree(tmp_path):
    work, target = a_worktree(tmp_path)

    result = discard.discard(work, target)

    assert result["removed"] is True
    assert not target.exists()
    assert str(target) not in git("worktree", "list", cwd=work)


def test_discard_keeps_a_worktree_holding_uncommitted_work(tmp_path):
    work, target = a_worktree(tmp_path)
    (target / "notes.txt").write_text("unsaved\n")

    result = discard.discard(work, target)

    assert result["removed"] is False
    assert (target / "notes.txt").read_text() == "unsaved\n"
    assert result["error"]


def test_the_discard_command_reads_the_root_from_facts_and_exits_ten_when_kept(tmp_path, artifacts, monkeypatch, capsys):
    work, target = a_worktree(tmp_path)
    (target / "notes.txt").write_text("unsaved\n")
    write_json(artifacts / "facts.json", facts(work))
    monkeypatch.setenv("KEEL_INPUT_DIR", str(target))
    monkeypatch.setenv("KEEL_INPUT_REASON", "rejected: not now")

    with pytest.raises(SystemExit) as caught:
        discard.cli()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["removed"] is False
    assert emitted["reason"] == "rejected: not now"


def test_discard_without_a_dir_ends_the_run_without_facts(artifacts, monkeypatch, capsys):
    monkeypatch.setenv("KEEL_INPUT_DIR", "")
    monkeypatch.setenv("KEEL_INPUT_REASON", "the request is empty")

    with pytest.raises(SystemExit) as caught:
        discard.cli()

    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out) == {
        "removed": False, "dir": "", "reason": "the request is empty"}
