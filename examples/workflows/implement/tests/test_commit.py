"""Tests for commit.run and the commit node.

`commit` stages the worktree's change (the paths `git status -z`
reports), commits it with a pathspec so pre-staged paths of other tasks
never ride along — one task takes the whole change in one commit, several
tasks one commit each with the leftovers in the last task's commit —
and exits 10 with the git error when `git add` fails, 10 `hook_failed`
with the hook's output when a commit hook refuses, never `--no-verify`.
"""

from __future__ import annotations
import json
import subprocess
from pathlib import Path
from types import SimpleNamespace
import pytest
import commit


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def make_repo(path: Path) -> Path:
    path.mkdir(parents=True)
    git("init", "-b", "main", cwd=path)
    git("config", "user.email", "t@example.com", cwd=path)
    git("config", "user.name", "T", cwd=path)
    (path / "README.md").write_text("# repo\n")
    git("add", "-A", cwd=path)
    git("commit", "-m", "init", cwd=path)
    git("checkout", "-b", "feat/demo-change", cwd=path)
    return path


def a_task(
    n: int = 1,
    subject: str = "feat(upload): retry the failed uploads",
    why: str = "the request asks for a retry",
    paths: list[str] | None = None,
) -> dict:
    return {
        "n": n,
        "name": f"task {n}",
        "files": [{"path": path, "action": "modify"} for path in (paths or ["src/upload.py"])],
        "commit_subject": subject,
        "commit_why": why,
        "requirements": [],
    }


def a_spec(tasks: list[dict] | None = None) -> dict:
    """A spec whose tasks plan the upload change by default."""
    return {
        "summary": "add a retry to the upload client",
        "requirements": [],
        "surfaces": [],
        "decisions": [],
        "tasks": tasks if tasks is not None else [a_task()],
        "forecast_lines": 20,
        "dependencies": [],
        "followups": [],
    }


@pytest.fixture()
def commit_env(tmp_path, monkeypatch):
    work = make_repo(tmp_path / "repo")
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    monkeypatch.setenv("KEEL_WORKDIR", str(work))
    commit.write_json(artifacts / "facts.json", {"root": str(work)})
    commit.write_json(artifacts / "spec.json", a_spec())
    return SimpleNamespace(work=work, artifacts=artifacts)


def install_refusing_hook(work: Path, message: str) -> None:
    hook = work / ".git" / "hooks" / "pre-commit"
    hook.write_text(f"#!/bin/sh\necho '{message}' >&2\nexit 1\n")
    hook.chmod(0o755)


def make_the_change(work: Path) -> None:
    (work / "src").mkdir()
    (work / "src" / "upload.py").write_text("def upload():\n    pass\n")


def test_the_change_is_committed_with_the_planned_subject_and_why(commit_env):
    make_the_change(commit_env.work)

    result = commit.run(commit_env.work, a_spec())

    assert result["ok"] is True
    assert result["committed"] == 1
    assert result["subjects"] == ["feat(upload): retry the failed uploads"]
    message = git("log", "-1", "--pretty=%B", cwd=commit_env.work)
    assert message.splitlines()[0] == "feat(upload): retry the failed uploads"
    assert "the request asks for a retry" in message
    # a clean tree: everything staged is committed
    assert git("status", "--porcelain", cwd=commit_env.work) == ""


def test_a_feat_body_ends_with_the_suite_result_verify_measured(commit_env):
    make_the_change(commit_env.work)

    commit.run(commit_env.work, a_spec(), verified="12 passed, 1 skipped")

    body = git("log", "-1", "--pretty=%b", cwd=commit_env.work)
    assert body.splitlines()[-1] == "Verified: 12 passed, 1 skipped"


def test_a_chore_body_carries_no_suite_result(commit_env):
    make_the_change(commit_env.work)

    commit.run(
        commit_env.work,
        a_spec([a_task(subject="chore(upload): the retry constant moves")]),
        verified="12 passed",
    )

    assert "Verified:" not in git("log", "-1", "--pretty=%b", cwd=commit_env.work)


def test_a_why_longer_than_a_body_line_is_wrapped_at_100(commit_env):
    make_the_change(commit_env.work)
    why = " ".join(["the upload client retries a failed upload"] * 8)

    commit.run(commit_env.work, a_spec([a_task(why=why)]))

    body = git("log", "-1", "--pretty=%b", cwd=commit_env.work)
    assert max(len(line) for line in body.splitlines()) <= 100
    assert " ".join(body.split()) == why


def a_fake_pre_commit(tmp_path: Path, monkeypatch, refuse: bool) -> Path:
    """`pre-commit` on PATH: at the commit-msg stage it logs the message file
    it is handed, then refuses or passes; any other stage passes."""
    log = tmp_path / "checked.log"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    script = bin_dir / "pre-commit"
    script.write_text(
        "#!/bin/sh\n"
        'case "$*" in *commit-msg*) ;; *) exit 0 ;; esac\n'
        'for last; do :; done\n'
        f'cat "$last" >> "{log}"\n'
        f'echo "--" >> "{log}"\n'
        + ('echo "commitlint: subject may not be empty" >&2\nexit 1\n' if refuse else "exit 0\n")
    )
    script.chmod(0o755)
    monkeypatch.setenv("PATH", f"{bin_dir}:/usr/bin:/bin")
    return log


def with_hooks_config(work: Path) -> None:
    """The repository's own `.pre-commit-config.yaml`, committed."""
    (work / ".pre-commit-config.yaml").write_text("repos: []\n")
    git("add", ".pre-commit-config.yaml", cwd=work)
    git("commit", "-m", "hooks", cwd=work)


def test_a_message_the_repository_s_commit_msg_hooks_refuse_commits_nothing(commit_env, tmp_path, monkeypatch):
    with_hooks_config(commit_env.work)
    a_fake_pre_commit(tmp_path, monkeypatch, refuse=True)
    make_the_change(commit_env.work)

    result = commit.run(commit_env.work, a_spec(), facts={})

    assert result["ok"] is False
    assert result["reason"] == "hook_failed"
    assert "commitlint: subject may not be empty" in result["hook_output"]
    assert git("log", "--pretty=%s", cwd=commit_env.work).splitlines() == ["hooks", "init"]


def test_a_message_is_checked_as_it_is_committed(commit_env, tmp_path, monkeypatch):
    with_hooks_config(commit_env.work)
    log = a_fake_pre_commit(tmp_path, monkeypatch, refuse=False)
    make_the_change(commit_env.work)

    result = commit.run(commit_env.work, a_spec(), facts={"ref": "#12"}, verified="3 passed")

    assert result["ok"] is True
    committed = git("log", "-1", "--pretty=%B", cwd=commit_env.work)
    assert log.read_text().split("--\n")[0].strip() == committed.strip()


def test_a_repository_without_hooks_runs_no_message_check(commit_env, tmp_path, monkeypatch):
    log = a_fake_pre_commit(tmp_path, monkeypatch, refuse=True)
    make_the_change(commit_env.work)

    result = commit.run(commit_env.work, a_spec(), facts={})

    assert result["ok"] is True
    assert not log.exists()


def test_the_ref_is_the_message_s_last_trailer(commit_env):
    make_the_change(commit_env.work)

    commit.run(commit_env.work, a_spec(), facts={"ref": "PROJ-12"}, verified="3 passed")

    body = git("log", "-1", "--pretty=%b", cwd=commit_env.work).splitlines()
    assert body[-2:] == ["Verified: 3 passed", "Refs: PROJ-12"]


def test_the_command_reads_the_suite_result_from_verify_json(commit_env, capsys):
    make_the_change(commit_env.work)
    commit.write_json(
        commit_env.artifacts / "checks" / "verify.json",
        {"ok": True, "problems": [], "detail": {"checks": {"suite": {"summary": "7 passed"}}}},
    )

    with pytest.raises(SystemExit):
        commit.main()

    assert git("log", "-1", "--pretty=%b", cwd=commit_env.work).splitlines()[-1] == "Verified: 7 passed"


def test_nothing_to_commit_is_reported_not_committed(commit_env):
    result = commit.run(commit_env.work, a_spec())

    assert result["ok"] is False
    assert result["committed"] == 0
    assert result["reason"] == "nothing to commit"


def test_several_tasks_commit_one_per_task_and_leftovers_in_the_last_task(
    commit_env,
):
    (commit_env.work / "src").mkdir()
    (commit_env.work / "src" / "upload.py").write_text("upload\n")
    (commit_env.work / "src" / "other.py").write_text("other\n")
    (commit_env.work / "loose.txt").write_text("loose\n")
    spec = a_spec(
        tasks=[
            a_task(n=1, paths=["src/upload.py"]),
            a_task(
                n=2,
                subject="feat(other): the other change",
                why="the request asks for it too",
                paths=["src/other.py"],
            ),
        ]
    )

    result = commit.run(commit_env.work, spec)

    assert result["ok"] is True
    assert result["committed"] == 2
    assert result["subjects"] == [
        "feat(upload): retry the failed uploads",
        "feat(other): the other change",
    ]
    # the leftovers ride in the LAST task's commit, never a keyless subject
    last = git("show", "--stat", "--pretty=", "HEAD", cwd=commit_env.work)
    assert "loose.txt" in last
    assert "src/other.py" in last
    subjects = git("log", "--pretty=%s", cwd=commit_env.work).splitlines()
    assert subjects == [
        "feat(other): the other change",
        "feat(upload): retry the failed uploads",
        "init",
    ]
    assert git("status", "--porcelain", cwd=commit_env.work) == ""


def test_a_single_task_takes_every_changed_path_in_one_commit(commit_env):
    make_the_change(commit_env.work)
    (commit_env.work / "notes.txt").write_text("notes\n")

    result = commit.run(commit_env.work, a_spec())

    assert result["committed"] == 1
    assert result["subjects"] == ["feat(upload): retry the failed uploads"]
    files = git("show", "--name-only", "--pretty=", "HEAD", cwd=commit_env.work)
    assert "src/upload.py" in files
    assert "notes.txt" in files


def test_build_output_an_install_or_the_suite_left_untracked_is_never_committed(commit_env):
    make_the_change(commit_env.work)
    info = commit_env.work / "src" / "upload.egg-info"
    info.mkdir()
    (info / "PKG-INFO").write_text("Name: upload\n")
    cache = commit_env.work / "src" / "__pycache__"
    cache.mkdir()
    (cache / "upload.cpython-312.pyc").write_text("")

    commit.run(commit_env.work, a_spec())

    files = git("show", "--name-only", "--pretty=", "HEAD", cwd=commit_env.work)
    assert files.splitlines() == ["src/upload.py"]


def test_the_plan_is_restored_and_the_worktree_stays_on_its_branch(commit_env):
    make_the_change(commit_env.work)

    commit.run(commit_env.work, a_spec())

    # the worktree is on its branch, nothing staged, no leftover plan
    assert git("rev-parse", "--abbrev-ref", "HEAD", cwd=commit_env.work) == "feat/demo-change"
    assert git("status", "--porcelain", cwd=commit_env.work) == ""


def test_a_refusing_hook_exits_ten_with_the_hook_output(commit_env):
    install_refusing_hook(commit_env.work, "the tree is unclean")
    make_the_change(commit_env.work)

    result = commit.run(commit_env.work, a_spec())

    assert result["ok"] is False
    assert result["committed"] == 0
    assert result["reason"] == "hook_failed"
    assert "the tree is unclean" in result["hook_output"]
    # nothing was committed
    assert git("log", "--pretty=%s", cwd=commit_env.work).splitlines() == ["init"]


def test_the_command_prints_the_hook_failure_json_and_exits_ten(commit_env, capsys):
    install_refusing_hook(commit_env.work, "no emojis")
    make_the_change(commit_env.work)
    monkeypatch = pytest.MonkeyPatch()

    try:
        with pytest.raises(SystemExit) as caught:
            commit.main()
    finally:
        monkeypatch.undo()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["ok"] is False
    assert emitted["reason"] == "hook_failed"
    assert "no emojis" in emitted["hook_output"]


def test_the_cli_dispatches_commit(commit_env, capsys):
    make_the_change(commit_env.work)
    monkeypatch = pytest.MonkeyPatch()

    try:
        with pytest.raises(SystemExit) as caught:
            commit.cli()
    finally:
        monkeypatch.undo()

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["ok"] is True
    assert emitted["subject"] == "feat(upload): retry the failed uploads"


def test_a_prestaged_path_of_another_task_never_rides_along(commit_env):
    (commit_env.work / "src").mkdir()
    (commit_env.work / "src" / "upload.py").write_text("upload\n")
    (commit_env.work / "src" / "other.py").write_text("other\n")
    # the agent pre-staged the other task's file
    git("add", "src/other.py", cwd=commit_env.work)
    spec = a_spec(
        tasks=[
            a_task(n=1, paths=["src/upload.py"]),
            a_task(n=2, subject="feat(other): the other", paths=["src/other.py"]),
        ]
    )

    result = commit.run(commit_env.work, spec)

    assert result["ok"] is True
    first = git("show", "--name-only", "--pretty=", "HEAD~1", cwd=commit_env.work)
    assert "src/upload.py" in first
    assert "src/other.py" not in first
    assert git("status", "--porcelain", cwd=commit_env.work) == ""


def test_a_non_ascii_path_commits(commit_env):
    (commit_env.work / "src").mkdir()
    (commit_env.work / "src" / "úplôad.py").write_text("upload\n")
    spec = a_spec(tasks=[a_task(paths=["src/úplôad.py"])])

    result = commit.run(commit_env.work, spec)

    assert result["ok"] is True
    # git quotes non-ASCII paths in its output; core.quotepath=off keeps
    # them readable
    git("config", "core.quotepath", "off", cwd=commit_env.work)
    files = git("show", "--name-only", "--pretty=", "HEAD", cwd=commit_env.work)
    assert "úplôad.py" in files


def test_a_failing_git_add_exits_ten_with_the_git_error(commit_env):
    make_the_change(commit_env.work)
    # a stale index lock makes `git add` fail
    (commit_env.work / ".git" / "index.lock").write_text("")

    result = commit.run(commit_env.work, a_spec())

    assert result["ok"] is False
    assert result["reason"] == "git_add_failed"
    assert "index.lock" in result["error"]
    # nothing was committed
    assert git("log", "--pretty=%s", cwd=commit_env.work).splitlines() == ["init"]


def test_the_command_records_the_repository_s_pre_push_hooks_after_the_commits(commit_env, monkeypatch, capsys, tmp_path):
    # without a default branch the run's base is the repository's first commit
    base = git("rev-parse", "HEAD", cwd=commit_env.work)
    with_hooks_config(commit_env.work)
    seen = tmp_path / "pre-push.args"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "pre-commit").write_text(
        f'#!/bin/sh\ncase "$*" in *pre-push*) echo "$@" > {seen} ;; esac\nexit 0\n')
    (bin_dir / "pre-commit").chmod(0o755)
    monkeypatch.setenv("PATH", f"{bin_dir}:/usr/bin:/bin")
    commit.write_json(commit_env.artifacts / "facts.json", {"root": str(commit_env.work)})
    make_the_change(commit_env.work)

    with pytest.raises(SystemExit) as caught:
        commit.main()

    assert caught.value.code == 0
    assert seen.read_text().split()[:5] == ["run", "--config", ".pre-commit-config.yaml", "--hook-stage", "pre-push"]
    assert seen.read_text().split()[5:7] == ["--from-ref", base]
    assert commit.read_json(commit_env.artifacts / "checks" / "pre-push.json")["ok"] is True


def test_a_file_the_run_s_commands_wrote_is_left_out_and_named(commit_env):
    make_the_change(commit_env.work)
    (commit_env.work / ".coverage").write_text("")
    commit.write_json(commit_env.artifacts / "generated.json", {"paths": [".coverage"]})

    result = commit.run(commit_env.work, a_spec())

    assert result["left_out"] == [".coverage"]
    assert git("show", "--name-only", "--pretty=", "HEAD", cwd=commit_env.work) == "src/upload.py"


def test_a_generated_file_a_task_plans_is_committed(commit_env):
    make_the_change(commit_env.work)
    commit.write_json(commit_env.artifacts / "generated.json", {"paths": ["src/upload.py"]})

    result = commit.run(commit_env.work, a_spec())

    assert result["left_out"] == []
    assert git("show", "--name-only", "--pretty=", "HEAD", cwd=commit_env.work) == "src/upload.py"
