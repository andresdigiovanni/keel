#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `workspace` node: the run's worktree and the baseline suite.

Creates `<home>/worktrees/<run-id>` on the run's branch, starting at
`origin/<default>` (the local `<default>` without an origin). A run that already has
a worktree on the branch reuses it. An existing local branch is fast-forwarded
to the start point when it is strictly behind, reused as is when it holds
unpushed commits, and a divergence exits 2. The setup command and then the
test command run in the worktree through the shell; `baseline.json` records
the command, its exit code, the red test ids and an output tail, and
`generated.json` the untracked files the two commands left. A git failure
exits 2, and so does a failing setup command: nothing built on it could be
checked. A failing test command is recorded, not a failed step.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import NoReturn


def git_run(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    """Run a git command in `cwd`, capturing output, never raising."""
    return subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )


def git_has_origin(cwd: Path) -> bool:
    return git_run(cwd, "remote", "get-url", "origin").returncode == 0


def git_start_point(cwd: Path, default: str) -> str:
    """The ref a run branches from and merges back into: `origin/<default>`,
    or the local `<default>` in a repository without an origin."""
    return f"origin/{default}" if git_has_origin(cwd) else default


def git_output(command: str, cwd: Path, *args: str) -> str:
    """Run git in `cwd` and return its stripped stdout.

    `command` names the calling command in the failure message;
    a git failure exits 2 with git's stderr.
    """
    done = git_run(cwd, *args)
    if done.returncode != 0:
        print(
            f"{command}: git {' '.join(args)} failed: {done.stderr.strip()}",
            file=sys.stderr,
        )
        sys.exit(2)
    return done.stdout.strip()


def artifacts() -> Path:
    """Return this run's `$KEEL_ARTIFACTS`, creating it if it is missing."""
    path = Path(os.environ["KEEL_ARTIFACTS"])
    path.mkdir(parents=True, exist_ok=True)
    return path


def tail(text: str | None, lines: int) -> str:
    """The last `lines` lines of `text`, stripped; "" for no text."""
    return "\n".join((text or "").strip().splitlines()[-lines:])


def shell(cmd: str, cwd: Path, env: dict | None = None) -> subprocess.CompletedProcess:
    """Run `cmd` through the shell in `cwd`, capturing text output; never raises on its exit."""
    return subprocess.run(
        cmd, shell=True, cwd=cwd, capture_output=True, text=True, check=False, env=env
    )


def emit(obj: dict, code: int = 0) -> NoReturn:
    """Print `obj` as the command's single JSON output line, then exit with `code`."""
    print(json.dumps(obj))
    sys.exit(code)


def read_json(path: Path) -> dict:
    """Read a JSON object from `path`."""
    with open(path) as stream:
        return json.load(stream)


def write_json(path: Path, obj) -> None:
    """Write `obj` as JSON to `path`, creating parent directories."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as stream:
        json.dump(obj, stream, indent=2)
        stream.write("\n")


def command_env(facts: dict) -> dict[str, str]:
    """The environment for the repository's own commands (setup, tests,
    lint, hooks): this process's, without this script's own `VIRTUAL_ENV`
    (so `uv` there uses the repository's)."""
    return {name: value for name, value in os.environ.items() if name != "VIRTUAL_ENV"}


RED_LINE = re.compile(r"^(?:FAILED|ERROR) (.+?)(?: - .*)?$")


def red_ids(text: str) -> list[str]:
    """Test ids from `FAILED <id>` / `ERROR <id>` lines, in order, unique."""
    ids = [
        match.group(1)
        for line in text.splitlines()
        if (match := RED_LINE.match(line))
    ]
    return list(dict.fromkeys(ids))


CONFIG = ".pre-commit-config.yaml"


# the repository's own instructions for agents and contributors, in the
# order the prompts list them
RULES = ("AGENTS.md", "CLAUDE.md", "CONTRIBUTING.md")


# pre-commit names each hook that failed on the line below its result
HOOK_ID = re.compile(r"^- hook id: (\S+)\s*$")


def pre_commit() -> list[str]:
    """pre-commit from PATH, else through uvx."""
    return ["pre-commit"] if shutil.which("pre-commit") else ["uvx", "pre-commit"]


def conventions(worktree: Path) -> dict:
    """`{hooks_config, rules}` for the run's worktree: the repository's own
    pre-commit config (`""` without one) and the rules files it has."""
    config = worktree / CONFIG
    return {
        "hooks_config": str(config) if config.is_file() else "",
        "rules": [str(worktree / name) for name in RULES if (worktree / name).is_file()],
    }


def failing_hooks(output: str) -> set[str]:
    """The ids of the hooks a pre-commit run reports as failed."""
    return {match.group(1) for line in output.splitlines() if (match := HOOK_ID.match(line))}


def configs(facts: dict) -> list[str]:
    """The pre-commit configs a change is held to: the repository's own, when it has one."""
    return [facts["hooks_config"]] if facts.get("hooks_config") else []


def baseline_hooks(root: Path, facts: dict) -> list[str]:
    """The hooks that already fail before any change: each config run over
    no file, so only the hooks that run whatever the files do."""
    red: set[str] = set()
    for config in configs(facts):
        done = subprocess.run(pre_commit() + ["run", "--config", config, "--files"], cwd=root,
                              capture_output=True, text=True, check=False, env=command_env(facts))
        red |= failing_hooks(done.stdout or "")
    return sorted(red)


COMMAND = "workspace"


TAIL_LINES = 10


def _fail(message: str) -> NoReturn:
    print(f"{COMMAND}: {message}", file=sys.stderr)
    sys.exit(2)


def _worktree_on(root: Path, target: Path, branch: str) -> bool:
    """Is `target` a registered worktree checked out on `branch`?"""
    listing = git_run(root, "worktree", "list", "--porcelain")
    if listing.returncode != 0:
        _fail(f"git worktree list failed: {listing.stderr.strip()}")
    path = branch_name = None
    for line in listing.stdout.splitlines():
        if line.startswith("worktree "):
            path = line.removeprefix("worktree ")
            branch_name = None
        elif line.startswith("branch "):
            branch_name = line.removeprefix("branch refs/heads/")
        if path == str(target) and branch_name == branch:
            return True
    return False


def _checked_out_at(root: Path, branch: str) -> Path | None:
    """The main checkout or worktree `branch` is checked out in, if any."""
    listing = git_run(root, "worktree", "list", "--porcelain")
    if listing.returncode != 0:
        _fail(f"git worktree list failed: {listing.stderr.strip()}")
    path = branch_name = None
    for line in listing.stdout.splitlines():
        if line.startswith("worktree "):
            path = line.removeprefix("worktree ")
            branch_name = None
        elif line.startswith("branch "):
            branch_name = line.removeprefix("branch refs/heads/")
        if branch_name == branch and path is not None:
            return Path(path)
    return None


def _prepare_branch(root: Path, branch: str, start: str) -> None:
    """Make a local `branch` usable as a worktree start, without `-B`.

    No local branch: nothing to do (`worktree add -b` creates it). A local
    branch equal to the start point: nothing to do. Strictly behind the
    start point (it is an ancestor): fast-forward it with `git branch -f`,
    which is safe exactly then and only possible while it is not checked
    out. Ahead of the start point (the start is its ancestor): keep it,
    with its unpushed commits. Diverged from it: exit 2 naming both
    commits.
    """
    exists = git_run(root, "show-ref", "--verify", "--quiet", f"refs/heads/{branch}")
    if exists.returncode != 0:
        return
    start_sha = git_output(COMMAND, root, "rev-parse", start)
    branch_sha = git_output(COMMAND, root, "rev-parse", branch)
    if branch_sha == start_sha:
        return
    if git_run(root, "merge-base", "--is-ancestor", branch_sha, start_sha).returncode == 0:
        # strictly behind: fast-forward (unreachable while checked out —
        # create() already refused a branch another worktree holds)
        moved = git_run(root, "branch", "-f", branch, start_sha)
        if moved.returncode != 0:
            _fail(f"git branch -f {branch} {start_sha} failed: {moved.stderr.strip()}")
        return
    if git_run(root, "merge-base", "--is-ancestor", start_sha, branch_sha).returncode == 0:
        return  # ahead: the local branch keeps its unpushed commits
    _fail(
        f"branch {branch} ({branch_sha}) diverged from {start} ({start_sha})"
    )


def _add_worktree(root: Path, target: Path, branch: str, start: str) -> None:
    """Create `target` as a worktree on `branch` (new) or reusing it."""
    exists = git_run(root, "show-ref", "--verify", "--quiet", f"refs/heads/{branch}")
    if exists.returncode == 0:
        args = ["worktree", "add", str(target), branch]
    else:
        args = ["worktree", "add", "-b", branch, str(target), start]
    done = git_run(root, *args)
    if done.returncode != 0:
        _fail(f"git {' '.join(args)} failed: {done.stderr.strip()}")


# the untracked files the run's own commands wrote (a coverage database, a
# report): `workspace` starts the list, `verify` adds to it, and neither
# `verify` nor `commit` takes one for the change
GENERATED = "generated.json"


LOCKFILES = frozenset({"uv.lock", "poetry.lock", "Pipfile.lock"})


def _untracked(worktree: Path) -> set[str]:
    listing = git_output(COMMAND, worktree, "ls-files", "--others", "--exclude-standard", "-z")
    return {path for path in listing.split("\0") if path}


def _baseline(facts: dict, worktree: Path) -> None:
    """The baseline, and in `generated.json` the untracked files its
    commands wrote: not those already there, which are work in progress of a
    reused worktree, nor a lockfile, which a dependency may ask for."""
    path = artifacts() / GENERATED
    known = set(read_json(path)["paths"]) if path.is_file() else set()
    before = _untracked(worktree)
    try:
        _run_baseline(facts, worktree)
    finally:
        # a failed setup's leftovers too: the resumed step finds them there
        written = {name for name in _untracked(worktree) - before if name.split("/")[-1] not in LOCKFILES}
        write_json(path, {"paths": sorted(known | written)})


def _run_baseline(facts: dict, worktree: Path) -> None:
    """Run setup then the suite in `worktree`; write `baseline.json`. A
    failing setup exits 2 once recorded."""
    out = artifacts()
    setup = facts.get("setup_cmd", "")
    if setup:
        done = shell(setup, worktree, command_env(facts))
        if done.returncode != 0:
            write_json(
                out / "baseline.json",
                {
                    "cmd": setup,
                    "code": done.returncode,
                    "red": [],
                    "summary": tail(done.stdout or done.stderr, TAIL_LINES),
                },
            )
            _fail(
                f"the setup command failed (exit {done.returncode}): {setup}\n"
                f"{tail(done.stderr or done.stdout, TAIL_LINES)}"
            )
    test = facts.get("test_cmd", "")
    done = shell(test, worktree, command_env(facts))
    write_json(
        out / "baseline.json",
        {
            "cmd": test,
            "code": done.returncode,
            "red": red_ids(done.stdout),
            "summary": tail(done.stdout or done.stderr, TAIL_LINES),
        },
    )


def create(facts: dict, run_id: str, home: Path) -> Path:
    """The run's worktree `<home>/worktrees/<run-id>` on the facts' branch.

    Fetches the start point, reuses the worktree the run already has on the
    branch, reuses a worktree under `<home>/worktrees/` that already holds
    the branch, and otherwise creates one from the start point after
    settling the local branch (fast-forward, keep, or exit 2).
    Records the baseline suite in `baseline.json`.
    """
    root = Path(facts["root"])
    branch = facts["branch"]
    target = home / "worktrees" / run_id
    remote_branch = facts["default_branch"]
    start = git_start_point(root, remote_branch)
    if git_has_origin(root):
        fetch = git_run(root, "fetch", "origin", remote_branch)
        if fetch.returncode != 0:
            _fail(f"git fetch origin {remote_branch} failed: {fetch.stderr.strip()}")
    if _worktree_on(root, target, branch):
        _baseline(facts, target)
        return target
    holder = _checked_out_at(root, branch)
    if holder is not None:
        if holder.is_relative_to(home / "worktrees"):
            _baseline(facts, holder)
            return holder
        _fail(
            f"branch {branch} is checked out at {holder}; switch it away first"
        )
    _prepare_branch(root, branch, start)
    _add_worktree(root, target, branch, start)
    _baseline(facts, target)
    return target


def main() -> None:
    out = artifacts()
    facts = read_json(out / "facts.json")
    home = Path(os.environ.get("KEEL_HOME") or Path.home() / ".keel")
    run_id = os.environ.get("KEEL_RUN_ID", "")
    target = create(facts, run_id, home)
    facts.update(conventions(target))
    write_json(out / "facts.json", facts)
    baseline = read_json(out / "baseline.json")
    baseline["hooks_red"] = baseline_hooks(target, facts)
    write_json(out / "baseline.json", baseline)
    emit({"dir": str(target)})


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"workspace: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"workspace: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
