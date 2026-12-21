#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `freshness` node: the run's branch against the target as it is now.

A run builds on `origin/<default>` (the local `<default>` without an origin)
as it was when it started; reviews of the
user's pull requests kept finding branches that had fallen behind, conflicted
with the target, or broke once merged. After `commit`, in the run's worktree
(`KEEL_WORKDIR`): fetch the target, count the commits the branch lacks, and
ask `git merge-tree` whether merging it conflicts. A branch that is behind
and merges cleanly is merged in a throwaway detached worktree, where the
setup and test commands run; a red test outside `baseline.json` is a problem.
The branch, its worktree and its index are never touched. Writes
`checks/freshness.json`; exit 0 fresh, 10 stale.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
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


STALE = 10


TAIL_LINES = 15


def _suite_on(root: Path, tree: str, target: str, facts: dict) -> dict:
    """Setup and the test command on the merge of HEAD and `target`, whose
    tree is `tree`, in a detached worktree removed afterwards."""
    merge = git_output(
        "freshness", root, "commit-tree", tree, "-p", "HEAD", "-p", target, "-m", "freshness"
    )
    scratch = Path(tempfile.mkdtemp(prefix="keelflow-fresh-"))
    detached = scratch / "merge"
    added = git_run(root, "worktree", "add", "--detach", str(detached), merge)
    if added.returncode != 0:
        shutil.rmtree(scratch, ignore_errors=True)
        return {"cmd": "", "code": None, "red": [], "error": added.stderr.strip()}
    env = command_env(facts)
    try:
        setup = facts.get("setup_cmd") or ""
        if setup:
            done = shell(setup, detached, env)
            if done.returncode != 0:
                return {
                    "cmd": setup,
                    "code": done.returncode,
                    "red": [],
                    "error": f"setup exit {done.returncode}: {tail(done.stderr or done.stdout, TAIL_LINES)}",
                }
        test_cmd = facts["test_cmd"]
        done = shell(test_cmd, detached, env)
        return {
            "cmd": test_cmd,
            "code": done.returncode,
            "red": red_ids(done.stdout),
            "summary": tail(done.stdout or done.stderr, TAIL_LINES),
        }
    finally:
        git_run(root, "worktree", "remove", "--force", str(detached))
        shutil.rmtree(scratch, ignore_errors=True)


def run(root: Path, facts: dict, baseline: dict) -> dict:
    """The freshness record of the branch checked out at `root`."""
    branch = facts.get("default_branch") or "main"
    target = git_start_point(root, branch)
    record: dict = {"ok": True, "behind": 0, "conflicts": [], "problems": [], "detail": {}}
    if git_has_origin(root):
        fetched = git_run(root, "fetch", "origin", branch)
        if fetched.returncode != 0:
            record["ok"] = False
            record["problems"].append(f"git fetch origin {branch} failed: {fetched.stderr.strip()}")
            return record
    behind = int(git_output("freshness", root, "rev-list", "--count", f"HEAD..{target}"))
    record["behind"] = behind
    if behind == 0:
        return record

    merged = git_run(root, "merge-tree", "--write-tree", "--name-only", "--no-messages", "HEAD", target)
    lines = merged.stdout.splitlines()
    if merged.returncode == 1:
        record["conflicts"] = [line for line in lines[1:] if line]
        plural = "commit" if behind == 1 else "commits"
        record["problems"].append(
            f"merging {target} ({behind} {plural} ahead) conflicts in"
            f" {', '.join(record['conflicts'])}: merge it and rerun the suite"
        )
    elif merged.returncode != 0:
        record["problems"].append(f"git merge-tree failed: {merged.stderr.strip()}")
    elif facts.get("test_cmd"):
        suite = _suite_on(root, lines[0], target, facts)
        record["detail"]["suite"] = suite
        known = set(baseline.get("red", []))
        outside = [test_id for test_id in suite["red"] if test_id not in known]
        if suite.get("error"):
            record["problems"].append(f"suite on the merge with {target}: {suite['error']}")
        elif outside:
            record["problems"].append(
                f"suite on the merge with {target}: "
                + ", ".join(f"{test_id} is not in the baseline" for test_id in outside)
            )
        elif not suite["red"] and suite["code"] != 0:
            record["problems"].append(
                f"suite on the merge with {target}: exit {suite['code']} with no test id — "
                f"{suite['summary'] or 'no output'}"
            )
    record["ok"] = not record["problems"]
    return record


def main() -> None:
    """The `freshness` command: json on stdout, exit 10 when stale."""
    out = artifacts()
    facts = read_json(out / "facts.json")
    baseline_path = out / "baseline.json"
    baseline = read_json(baseline_path) if baseline_path.is_file() else {}
    root = Path(os.environ.get("KEEL_WORKDIR") or facts.get("root") or os.getcwd())
    result = run(root, facts, baseline)
    write_json(out / "checks" / "freshness.json", result)
    emit(result, 0 if result["ok"] else STALE)


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"freshness: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"freshness: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
