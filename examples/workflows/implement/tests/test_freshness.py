"""Tests for freshness.run and the freshness node.

The run's committed branch is held to the target as it is now: how far
behind `origin/<default>` it is, whether merging it conflicts, and — when
it is behind and merges cleanly — whether the suite still holds on the
merge result. The repositories are real: a bare origin, the run's clone,
and a second clone that moves the target.
"""

from __future__ import annotations
import json
import subprocess
from pathlib import Path
from types import SimpleNamespace
import pytest
import freshness


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=False)
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def configure(repo: Path) -> None:
    git("config", "user.email", "t@example.com", cwd=repo)
    git("config", "user.name", "T", cwd=repo)


@pytest.fixture()
def repos(tmp_path):
    """origin (bare, `main`), the run's clone on a committed work branch,
    and another clone that can push to `main`."""
    origin = tmp_path / "origin.git"
    git("init", "--bare", "-b", "main", str(origin), cwd=tmp_path)
    seed = tmp_path / "seed"
    git("clone", str(origin), str(seed), cwd=tmp_path)
    configure(seed)
    (seed / "src").mkdir()
    (seed / "src" / "a.py").write_text("A = 1\n")
    git("add", "-A", cwd=seed)
    git("commit", "-m", "init", cwd=seed)
    git("push", "origin", "main", cwd=seed)
    work = tmp_path / "work"
    git("clone", str(origin), str(work), cwd=tmp_path)
    configure(work)
    git("checkout", "-b", "feat/demo", cwd=work)
    (work / "src" / "b.py").write_text("B = 1\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "the run's change", cwd=work)
    return SimpleNamespace(origin=origin, seed=seed, work=work)


def move_target(seed: Path, path: str, text: str) -> None:
    target = seed / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text)
    git("add", "-A", cwd=seed)
    git("commit", "-m", f"dev touches {path}", cwd=seed)
    git("push", "origin", "main", cwd=seed)


def a_facts(test_cmd: str = "true") -> dict:
    return {"default_branch": "main", "test_cmd": test_cmd, "setup_cmd": ""}


RED_ON_DEV_FILE = (
    "if [ -f src/dev.py ]; then echo 'FAILED tests/test_x.py::test_y'; exit 1; fi; echo '1 passed'"
)


def test_a_branch_level_with_the_target_is_fresh_and_runs_no_suite(repos):
    result = freshness.run(repos.work, a_facts(test_cmd="false"), {"red": []})

    assert result["ok"] is True
    assert result["behind"] == 0
    assert result["conflicts"] == []
    assert "suite" not in result["detail"]


def test_a_branch_whose_merge_conflicts_names_the_conflicting_files(repos):
    move_target(repos.seed, "src/b.py", "B = 2\n")

    result = freshness.run(repos.work, a_facts(), {"red": []})

    assert result["ok"] is False
    assert result["behind"] == 1
    assert result["conflicts"] == ["src/b.py"]
    assert result["problems"] == [
        "merging origin/main (1 commit ahead) conflicts in src/b.py: merge it and rerun the suite"
    ]


def test_a_clean_merge_whose_suite_goes_red_names_the_new_red_test(repos):
    move_target(repos.seed, "src/dev.py", "D = 1\n")

    result = freshness.run(repos.work, a_facts(test_cmd=RED_ON_DEV_FILE), {"red": []})

    assert result["ok"] is False
    assert result["problems"] == [
        "suite on the merge with origin/main: tests/test_x.py::test_y is not in the baseline"
    ]


def test_a_red_test_the_baseline_already_had_is_not_a_problem(repos):
    move_target(repos.seed, "src/dev.py", "D = 1\n")

    result = freshness.run(
        repos.work, a_facts(test_cmd=RED_ON_DEV_FILE), {"red": ["tests/test_x.py::test_y"]}
    )

    assert result["ok"] is True


def test_a_clean_merge_whose_suite_holds_is_fresh_and_says_how_far_behind(repos):
    move_target(repos.seed, "src/dev.py", "D = 1\n")
    move_target(repos.seed, "src/dev2.py", "E = 1\n")

    result = freshness.run(repos.work, a_facts(test_cmd="echo '3 passed'"), {"red": []})

    assert result["ok"] is True
    assert result["behind"] == 2
    assert result["detail"]["suite"]["code"] == 0


def test_the_merge_suite_leaves_the_branch_and_its_worktree_untouched(repos):
    move_target(repos.seed, "src/dev.py", "D = 1\n")
    head = git("rev-parse", "HEAD", cwd=repos.work)

    freshness.run(repos.work, a_facts(test_cmd="touch made-by-suite"), {"red": []})

    assert git("rev-parse", "HEAD", cwd=repos.work) == head
    assert git("status", "--porcelain", cwd=repos.work) == ""
    assert len(git("worktree", "list", "--porcelain", cwd=repos.work).split("worktree ")) == 2


def test_without_origin_the_branch_is_measured_against_the_local_default_branch(
    tmp_path,
):
    work = tmp_path / "local"
    git("init", "-b", "main", str(work), cwd=tmp_path)
    configure(work)
    (work / "a.py").write_text("A = 1\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "init", cwd=work)
    git("checkout", "-b", "feat/demo", cwd=work)
    (work / "b.py").write_text("B = 1\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "the run's change", cwd=work)
    git("checkout", "main", cwd=work)
    (work / "a.py").write_text("A = 2\n")
    git("commit", "-am", "main moves on", cwd=work)
    git("checkout", "feat/demo", cwd=work)

    result = freshness.run(work, a_facts(), {"red": []})

    assert result["problems"] == []
    assert result["behind"] == 1


def test_a_target_that_cannot_be_fetched_is_a_problem(repos):
    git("remote", "set-url", "origin", str(repos.origin) + "-gone", cwd=repos.work)

    result = freshness.run(repos.work, a_facts(), {"red": []})

    assert result["ok"] is False
    assert result["problems"][0].startswith("git fetch origin main failed:")


def test_the_command_writes_checks_freshness_json_and_exits_ten_when_stale(
    repos, tmp_path, monkeypatch, capsys
):
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    monkeypatch.setenv("KEEL_WORKDIR", str(repos.work))
    freshness.write_json(artifacts / "facts.json", a_facts())
    freshness.write_json(artifacts / "baseline.json", {"red": []})
    move_target(repos.seed, "src/b.py", "B = 2\n")

    with pytest.raises(SystemExit) as stop:
        freshness.cli()

    assert stop.value.code == 10
    emitted = json.loads(capsys.readouterr().out.strip().splitlines()[-1])
    assert emitted["conflicts"] == ["src/b.py"]
    assert freshness.read_json(artifacts / "checks" / "freshness.json") == emitted
