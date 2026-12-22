#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `commit` node: the worktree's change as planned commits.

Stages the worktree's change — the paths `git status --porcelain -z`
reports, untracked included except build output (`is_build_output`) and the files
the run's own commands wrote (`generated.json`), quoted paths unquoted — and commits it one
task at a time with a pathspec (`git commit -m … -- <paths>`), so a path
another task pre-staged never rides along: each task commits exactly its
own files, and every changed path no task names joins the LAST task's
commit under its own subject — one task takes the whole change in one
commit. A `git add` failure exits 10 with the git error; a commit hook
that refuses ends the command (`hook_failed`, exit 10) with the hook's
output — never `--no-verify`. Runs in `KEEL_WORKDIR`.

The message: the subject, the why wrapped at 100 characters, a feat or fix
body ending with `Verified: <counts>` (the suite result verify measured),
and a `Refs: <ref>` trailer when the run has a ref. In a repository with a
`.pre-commit-config.yaml` every planned message is first handed to its
`commit-msg` hooks (whether or not the clone installed them): a refusal
commits nothing.
"""

from __future__ import annotations

import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import textwrap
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


def git_run_base(root: Path, facts: dict) -> str:
    """The commit the run's change is measured from: the merge-base with
    the start point, else the repository's first commit."""
    default = facts.get("default_branch") or ""
    if default:
        merge = git_run(root, "merge-base", "HEAD", git_start_point(root, default))
        if merge.returncode == 0 and merge.stdout.strip():
            return merge.stdout.strip()
    first = git_run(root, "rev-list", "--max-parents=0", "HEAD")
    if first.returncode == 0 and first.stdout.strip():
        return first.stdout.splitlines()[-1]
    return ""


def artifacts() -> Path:
    """Return this run's `$KEEL_ARTIFACTS`, creating it if it is missing."""
    path = Path(os.environ["KEEL_ARTIFACTS"])
    path.mkdir(parents=True, exist_ok=True)
    return path


def tail(text: str | None, lines: int) -> str:
    """The last `lines` lines of `text`, stripped; "" for no text."""
    return "\n".join((text or "").strip().splitlines()[-lines:])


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


CONFIG = ".pre-commit-config.yaml"


TAIL = 40


def pre_commit() -> list[str]:
    """pre-commit from PATH, else through uvx."""
    return ["pre-commit"] if shutil.which("pre-commit") else ["uvx", "pre-commit"]


def holds(root: Path) -> bool:
    """Whether the repository has hooks of its own to hold the change to."""
    return (root / CONFIG).is_file()


def pre_push(root: Path, facts: dict, base: str) -> None:
    """Run the repository's pre-push hooks over `base..HEAD` and write
    `checks/pre-push.json`; without a hooks config, the record says why."""
    target = artifacts() / "checks" / "pre-push.json"
    if not holds(root):
        write_json(target, {"ok": True, "ran": False, "reason": f"no {CONFIG}"})
        return
    command = pre_commit() + ["run", "--config", CONFIG, "--hook-stage", "pre-push",
                              "--from-ref", base, "--to-ref", "HEAD"]
    done = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False,
                          env=command_env(facts))
    output = tail((done.stdout or "") + (done.stderr or ""), TAIL)
    record = {"ok": done.returncode == 0, "cmd": shlex.join(command), "code": done.returncode, "output": output}
    if done.returncode != 0:
        record["problems"] = [f"pre-push hooks exited {done.returncode}: {output or 'no output'}"]
    write_json(target, record)


# directories the tools themselves write into a tree while a run is in
# flight; the change the spec plans never lives there
CACHE_DIRS = frozenset({".pytest_cache", "__pycache__", ".mypy_cache", ".ruff_cache"})


def is_build_output(path: str) -> bool:
    """A path under a tool's cache directory or an editable install's
    `*.egg-info`: written by the run's tools, never part of the change."""
    return any(part in CACHE_DIRS or part.endswith(".egg-info") for part in path.split("/"))


# spec-check/spec_check.py checks the spec's planned subjects with the same two rules
EXPLAINED_TYPES = ("feat", "fix")


TYPED = re.compile(r"^(?P<type>[a-z]+)[(!:]")


FAILED = 10


BODY_WIDTH = 100


# the untracked files the run's own commands wrote, listed by `workspace`
# and `verify`
GENERATED = "generated.json"


def _generated(spec: dict) -> set[str]:
    """The paths `generated.json` lists, but for those a task plans."""
    path = artifacts() / GENERATED
    planned = {file.get("path") for task in spec.get("tasks", []) for file in task.get("files", [])}
    return set(read_json(path)["paths"]) - planned if path.is_file() else set()


def _status(root: Path) -> list[tuple[str, str]]:
    """The changed paths as `(status, path)`: `git status --porcelain -z`
    (NUL-separated, quotes never wrap a path), staged and unstaged
    together, untracked included unless it is build output, deletions
    included."""
    listing = git_run(
        root, "status", "--porcelain", "-z", "--untracked-files=all", "--no-renames"
    )
    entries: list[tuple[str, str]] = []
    for record in listing.stdout.split("\0"):
        if len(record) < 4:
            continue
        if record[:2] == "??" and is_build_output(record[3:]):
            continue
        entries.append((record[:2], record[3:]))
    return entries


def _plan(spec: dict, status: list[tuple[str, str]]) -> list[dict]:
    """The commit plan: one entry per task that has paths in the change.

    A task commits every changed path its files list names; every changed
    path no task names — an untracked lockfile, a lockfile behind a
    dependency decision — joins the LAST planned task's commit under its
    own subject. Tasks with nothing changed are skipped; with a single
    task the whole change is its one commit.
    """
    changed = [path for _status, path in status]
    claimed: set[str] = set()
    entries: list[dict] = []
    for task in spec.get("tasks", []):
        paths = [
            file["path"]
            for file in task.get("files", [])
            if file.get("path") in changed and file["path"] not in claimed
        ]
        if not paths:
            continue
        claimed.update(paths)
        entries.append(
            {
                "subject": task.get("commit_subject", ""),
                "why": task.get("commit_why", ""),
                "paths": paths,
            }
        )
    leftovers = [path for path in changed if path not in claimed]
    if leftovers and entries:
        entries[-1]["paths"] = entries[-1]["paths"] + leftovers
    elif leftovers:
        # no task claims anything: everything rides in one commit under the
        # first task's subject — the spec always has one
        entries.append(
            {
                "subject": (spec.get("tasks") or [{}])[0].get("commit_subject", ""),
                "why": (spec.get("tasks") or [{}])[0].get("commit_why", ""),
                "paths": leftovers,
            }
        )
    return entries


def message(subject: str, why: str, verified: str = "", ref: str = "") -> str:
    """The commit message: the subject, then the why with each line wrapped
    at 100 characters, then `Verified: <counts>` for a feat or fix, then
    `Refs: <ref>` when there is one."""
    body = [
        wrapped
        for line in why.splitlines()
        for wrapped in (textwrap.wrap(line, BODY_WIDTH, break_long_words=False) or [""])
    ]
    typed = TYPED.match(subject)
    if verified and typed and typed.group("type") in EXPLAINED_TYPES:
        body.append(f"Verified: {verified}")
    if ref:
        body.append(f"Refs: {ref}")
    text = "\n".join(body).strip()
    return f"{subject}\n\n{text}" if text else subject


def _message_refusal(root: Path, facts: dict, text: str) -> str:
    """The repository's `commit-msg` hooks over `text`: "" when they pass,
    else their output."""
    with tempfile.NamedTemporaryFile("w", suffix=".msg", delete=False) as stream:
        stream.write(text + "\n")
    try:
        command = pre_commit() + ["run", "--config", CONFIG, "--hook-stage", "commit-msg",
                                  "--commit-msg-filename", stream.name]
        done = subprocess.run(
            command, cwd=root, capture_output=True, text=True, check=False,
            env=command_env(facts),
        )
    finally:
        os.unlink(stream.name)
    if done.returncode == 0:
        return ""
    return (done.stdout + done.stderr).strip() or f"commit-msg hooks exited {done.returncode}"


def _commit(root: Path, entry: dict) -> tuple[str, str]:
    """Stage `entry`'s paths and commit them with its message and a
    pathspec. Returns `(step, output)`: `""` on success, else which git
    step failed (`git_add` / `git_commit`) and its output."""
    added = git_run(root, "add", "--", *entry["paths"])
    if added.returncode != 0:
        return "git_add", (added.stdout + added.stderr).strip()
    done = git_run(root, "commit", "-m", entry["message"], "--", *entry["paths"])
    if done.returncode != 0:
        return "git_commit", (done.stdout + done.stderr).strip()
    return "", ""


def _failure(reason: str, output: str, subjects: list[str], hook: bool) -> dict:
    print(output, file=sys.stderr)
    return {
        "ok": False,
        "reason": reason,
        "error": output,
        "hook_output": output if hook else "",
        "committed": len(subjects),
        "subjects": subjects,
        "subject": "",
    }


def run(root: Path, spec: dict, facts: dict | None = None, verified: str = "") -> dict:
    """The worktree's change as planned commits.

    Returns `{ok, committed, subjects, subject, left_out}` — `subject` the
    last commit's, `left_out` the generated files not committed. A staging or commit
    failure returns `{ok: false, reason: git_add_failed, error}` when
    `git add` failed, `hook_failed` with its output when a hook — or the
    repository's `commit-msg` hooks, run before any commit — refused; a change with nothing to commit is `{ok: false, reason:
    nothing to commit}`. `verified` is the suite's counts for the
    verification line; the facts' `ref` is the `Refs:` trailer.
    """
    facts = facts or {}
    generated = _generated(spec)
    entries = _status(root)
    left_out = [path for code, path in entries if code == "??" and path in generated]
    status = [entry for entry in entries if entry[1] not in left_out]
    if not status:
        return {
            "ok": False,
            "reason": "nothing to commit",
            "committed": 0,
            "subjects": [],
            "subject": "",
        }
    subjects: list[str] = []
    plan = _plan(spec, status)
    for entry in plan:
        entry["message"] = message(entry["subject"], entry["why"], verified, facts.get("ref") or "")
        refusal = _message_refusal(root, facts, entry["message"]) if holds(root) else ""
        if refusal:
            return _failure("hook_failed", refusal, subjects, hook=True)
    for entry in plan:
        step, output = _commit(root, entry)
        if step:
            reason = "git_add_failed" if step == "git_add" else "hook_failed"
            return _failure(reason, output, subjects, hook=step == "git_commit")
        subjects.append(entry["subject"])
    return {
        "ok": True,
        "committed": len(subjects),
        "subjects": subjects,
        "subject": subjects[-1],
        "left_out": left_out,
    }


def main() -> None:
    """The `commit` command: json on stdout on every path."""
    out = artifacts()
    workdir = Path(os.environ["KEEL_WORKDIR"])
    facts = read_json(out / "facts.json") if (out / "facts.json").is_file() else {}
    verify_path = out / "checks" / "verify.json"
    verify_record = read_json(verify_path) if verify_path.is_file() else {}
    verified = (
        verify_record.get("detail", {}).get("checks", {}).get("suite", {}).get("summary", "")
    )
    result = run(workdir, read_json(out / "spec.json"), facts, verified)
    if result["ok"]:
        # the repository's pre-push hooks over the branch's commits, recorded for
        # the report; they never fail the step
        pre_push(workdir, facts, git_run_base(workdir, facts))
    code = FAILED if not result["ok"] else 0
    emit(result, code)


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"commit: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"commit: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
