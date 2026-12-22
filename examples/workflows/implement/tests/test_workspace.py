"""Tests for workspace.create and the workspace node."""

from __future__ import annotations
import json
import os
import subprocess
import sys
from pathlib import Path
import pytest
import workspace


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


def add_origin(work: Path, tmp_path: Path, slug: str = "demo") -> Path:
    bare = tmp_path / "origins" / slug
    bare.mkdir(parents=True)
    git("init", "--bare", "-b", "main", cwd=bare)
    git("remote", "add", "origin", str(bare), cwd=work)
    git("push", "origin", "main", cwd=work)
    return bare


def push_from_clone(origin: Path, clone_root: Path, message: str, branch: str = "main") -> str:
    """Commit on `branch` in a clone of `origin`, push it, return its sha."""
    clone_root.mkdir(parents=True, exist_ok=True)
    clone = clone_root / branch.replace("/", "-")
    git("clone", str(origin), str(clone))
    git("config", "user.email", "t@example.com", cwd=clone)
    git("config", "user.name", "T", cwd=clone)
    if branch != "main":
        git("checkout", "-b", branch, cwd=clone)
    (clone / "README.md").write_text(f"# {message}\n")
    git("add", "-A", cwd=clone)
    git("commit", "-m", message, cwd=clone)
    git("push", "origin", branch, cwd=clone)
    return git("rev-parse", "HEAD", cwd=clone)


def commit_on(work: Path, branch: str, message: str) -> str:
    """Commit on `branch` in `work`, return the new head sha."""
    git("checkout", "-q", branch, cwd=work)
    (work / "README.md").write_text(f"# {message}\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", message, cwd=work)
    return git("rev-parse", "HEAD", cwd=work)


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


def test_the_worktree_lives_on_the_branch_and_starts_at_origin_main(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    origin = add_origin(work, tmp_path)
    pushed = push_from_clone(origin, tmp_path / "clones", "advance the default branch")

    dir = workspace.create(facts(work), "run-1", tmp_path / "home")

    assert dir == tmp_path / "home" / "worktrees" / "run-1"
    assert git("rev-parse", "--abbrev-ref", "HEAD", cwd=dir) == "feat/demo-change"
    assert git("rev-parse", "HEAD", cwd=dir) == pushed


def test_rerunning_with_the_same_run_id_reuses_the_worktree(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)

    dir = workspace.create(facts(work), "run-1", tmp_path / "home")
    head = git("rev-parse", "HEAD", cwd=dir)
    (dir / "notes.txt").write_text("in progress\n")

    again = workspace.create(facts(work), "run-1", tmp_path / "home")

    assert again == dir
    assert git("rev-parse", "HEAD", cwd=again) == head
    assert (dir / "notes.txt").read_text() == "in progress\n"


def test_a_local_branch_with_an_unpushed_commit_is_the_worktree_head(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)
    git("branch", "feat/demo-change", "origin/main", cwd=work)
    unpushed = commit_on(work, "feat/demo-change", "an unpushed local commit")
    git("checkout", "-q", "main", cwd=work)

    dir = workspace.create(facts(work), "run-1", tmp_path / "home")

    assert git("rev-parse", "HEAD", cwd=dir) == unpushed


def test_a_local_branch_behind_origin_is_fast_forwarded(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    origin = add_origin(work, tmp_path)
    pushed = push_from_clone(origin, tmp_path / "clones", "advance the default branch")
    git("fetch", "origin", "main", cwd=work)
    git("branch", "feat/demo-change", "origin/main~1", cwd=work)

    dir = workspace.create(facts(work), "run-1", tmp_path / "home")

    assert git("rev-parse", "HEAD", cwd=dir) == pushed


def test_an_existing_local_branch_even_with_origin_is_reused_without_recreating_it(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)
    git("branch", "feat/demo-out", "origin/main", cwd=work)

    dir = workspace.create(facts(work, branch="feat/demo-out"), "run-1", tmp_path / "home")

    assert git("rev-parse", "--abbrev-ref", "HEAD", cwd=dir) == "feat/demo-out"


def test_a_local_branch_that_diverged_from_origin_exits_two(tmp_path, artifacts, capsys):
    work = make_repo(tmp_path / "repo")
    origin = add_origin(work, tmp_path)
    push_from_clone(origin, tmp_path / "clones", "advance the default branch")
    git("branch", "feat/demo-change", "origin/main", cwd=work)
    work_head = commit_on(work, "feat/demo-change", "a local commit")
    git("checkout", "-q", "main", cwd=work)
    # make origin/main diverge: add another commit on main in a clone and push
    clone = tmp_path / "clones" / "diverge"
    clone.mkdir(parents=True)
    git("clone", str(origin), str(clone))
    git("config", "user.email", "t@example.com", cwd=clone)
    git("config", "user.name", "T", cwd=clone)
    (clone / "README.md").write_text("# diverged\n")
    git("add", "-A", cwd=clone)
    git("commit", "-m", "remote diverges", cwd=clone)
    git("push", "origin", "main", cwd=clone)
    origin_head = git("rev-parse", "HEAD", cwd=clone)
    assert origin_head != work_head

    with pytest.raises(SystemExit) as caught:
        workspace.create(facts(work), "run-1", tmp_path / "home")

    assert caught.value.code == 2
    err = capsys.readouterr().err
    assert "feat/demo-change" in err
    assert work_head in err
    assert origin_head in err


def test_a_repository_without_origin_starts_at_its_local_default_branch(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    head = commit_on(work, "main", "local work on main")

    dir = workspace.create(facts(work), "run-1", tmp_path / "home")

    assert git("rev-parse", "--abbrev-ref", "HEAD", cwd=dir) == "feat/demo-change"
    assert git("rev-parse", "HEAD", cwd=dir) == head


def test_a_failed_fetch_exits_two_with_the_git_error_on_stderr(
    tmp_path, artifacts, capsys
):
    work = make_repo(tmp_path / "repo")
    git("remote", "add", "origin", str(tmp_path / "missing"), cwd=work)

    with pytest.raises(SystemExit) as caught:
        workspace.create(facts(work), "run-1", tmp_path / "home")

    assert caught.value.code == 2
    assert "workspace: git fetch" in capsys.readouterr().err


def test_a_branch_checked_out_in_another_worktree_under_home_is_reused(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)
    other = tmp_path / "home" / "worktrees" / "run-2"
    git("worktree", "add", str(other), "-b", "feat/demo-change", "origin/main", cwd=work)

    dir = workspace.create(facts(work), "run-1", tmp_path / "home")

    assert dir == other


def test_a_branch_checked_out_at_the_users_checkout_exits_two(tmp_path, artifacts, capsys):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)
    git("checkout", "-q", "-b", "feat/demo-change", "origin/main", cwd=work)

    with pytest.raises(SystemExit) as caught:
        workspace.create(facts(work), "run-1", tmp_path / "home")

    assert caught.value.code == 2
    err = capsys.readouterr().err
    assert "feat/demo-change is checked out at" in err
    assert "switch it away first" in err
    assert str(work) in err


FAILING_TESTS = """\
import pytest


def test_ok():
    assert True


def test_broken():
    assert 1 == 2


@pytest.fixture()
def broken_fixture():
    raise RuntimeError("no fixture")


def test_error(broken_fixture):
    assert True
"""


def commit_tests(work: Path, body: str) -> None:
    (work / "tests").mkdir()
    (work / "tests" / "test_baseline.py").write_text(body)
    git("add", "-A", cwd=work)
    git("commit", "-m", "tests", cwd=work)


def test_the_baseline_records_the_red_ids_of_a_failing_suite(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    commit_tests(work, FAILING_TESTS)
    add_origin(work, tmp_path)
    test_cmd = f"{sys.executable} -m pytest -q"

    workspace.create(facts(work, test_cmd=test_cmd), "run-1", tmp_path / "home")

    baseline = json.loads((artifacts / "baseline.json").read_text())
    assert baseline["cmd"] == test_cmd
    assert baseline["code"] == 1
    assert set(baseline["red"]) == {
        "tests/test_baseline.py::test_broken",
        "tests/test_baseline.py::test_error",
    }
    assert baseline["summary"]


def test_a_collection_error_without_test_ids_is_red():
    text = (
        "ERROR tests/test_import.py - ModuleNotFoundError: "
        "No module named 'missing_module_xyz'\n"
    )

    assert workspace.red_ids(text) == ["tests/test_import.py"]


def test_a_parametrized_id_with_a_space_is_red_kept_whole():
    text = (
        "FAILED tests/test_param.py::test_greet[hello world] - "
        "AssertionError: assert 'hello world' == 'nope'\n"
    )

    assert workspace.red_ids(text) == [
        "tests/test_param.py::test_greet[hello world]"
    ]


def test_a_green_suite_records_an_empty_red_list(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    commit_tests(work, "def test_ok():\n    assert True\n")
    add_origin(work, tmp_path)
    test_cmd = f"{sys.executable} -m pytest -q"

    workspace.create(facts(work, test_cmd=test_cmd), "run-1", tmp_path / "home")

    baseline = json.loads((artifacts / "baseline.json").read_text())
    assert baseline["cmd"] == test_cmd
    assert baseline["code"] == 0
    assert baseline["red"] == []
    assert baseline["summary"]


def test_a_failing_setup_command_stops_the_run_naming_it_and_the_suite_is_not_run(
    tmp_path, artifacts, capsys
):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)

    setup = "touch half-built; echo no index >&2; exit 3"
    with pytest.raises(SystemExit) as caught:
        workspace.create(
            facts(work, setup_cmd=setup, test_cmd="exit 5"), "run-1", tmp_path / "home"
        )

    assert caught.value.code == 2
    err = capsys.readouterr().err
    assert "the setup command failed (exit 3)" in err
    assert "no index" in err
    baseline = json.loads((artifacts / "baseline.json").read_text())
    assert baseline == {"cmd": setup, "code": 3, "red": [], "summary": "no index"}
    assert workspace.read_json(artifacts / "generated.json") == {"paths": ["half-built"]}


def test_the_files_the_baseline_leaves_are_generated_but_not_a_lockfile(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)

    workspace.create(
        facts(work, setup_cmd="touch uv.lock", test_cmd="touch .coverage"), "run-1", tmp_path / "home"
    )

    assert workspace.read_json(artifacts / "generated.json") == {"paths": [".coverage"]}


def test_work_in_progress_of_a_reused_worktree_is_not_generated(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path)
    dir = workspace.create(facts(work, test_cmd="touch .coverage"), "run-1", tmp_path / "home")
    (dir / "notes.txt").write_text("in progress\n")

    workspace.create(facts(work, test_cmd="touch .coverage"), "run-1", tmp_path / "home")

    assert workspace.read_json(artifacts / "generated.json") == {"paths": [".coverage"]}


def test_the_workspace_command_prints_the_worktree_dir_and_records_the_conventions(
    tmp_path, monkeypatch, capsys, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / ".pre-commit-config.yaml").write_text("repos: []\n")
    (work / "AGENTS.md").write_text("# rules\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "conventions", cwd=work)
    add_origin(work, tmp_path)
    workspace.write_json(artifacts / "facts.json", facts(work))
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "pre-commit").write_text(
        '#!/bin/sh\nprintf "pytest-config...Failed\\n- hook id: pytest-config\\n"\nexit 1\n')
    (bin_dir / "pre-commit").chmod(0o755)
    monkeypatch.setenv("PATH", f"{bin_dir}:{os.environ['PATH']}")
    monkeypatch.setenv("KEEL_RUN_ID", "run-1")
    monkeypatch.setenv("KEEL_HOME", str(tmp_path / "home"))

    with pytest.raises(SystemExit) as caught:
        workspace.cli()

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    target = tmp_path / "home" / "worktrees" / "run-1"
    assert emitted == {"dir": str(target)}
    # the repository's own hooks and rules, read from the worktree
    written = workspace.read_json(artifacts / "facts.json")
    assert written["hooks_config"] == str(target / ".pre-commit-config.yaml")
    assert written["rules"] == [str(target / "AGENTS.md")]
    # the hooks that fail with no change are the baseline verify measures against
    assert workspace.read_json(artifacts / "baseline.json")["hooks_red"] == ["pytest-config"]


def test_a_repository_without_conventions_has_no_hooks_config_and_no_rules(tmp_path):
    work = make_repo(tmp_path / "repo")

    assert workspace.conventions(work) == {"hooks_config": "", "rules": []}


def test_every_rules_file_the_repository_has_is_listed_in_order(tmp_path):
    work = make_repo(tmp_path / "repo")
    for name in ("CONTRIBUTING.md", "CLAUDE.md", "AGENTS.md"):
        (work / name).write_text("# rules\n")

    assert workspace.conventions(work)["rules"] == [
        str(work / "AGENTS.md"), str(work / "CLAUDE.md"), str(work / "CONTRIBUTING.md")]


def test_without_a_hooks_config_no_hook_is_red_at_the_baseline(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")

    assert workspace.baseline_hooks(work, facts(work, hooks_config="")) == []
