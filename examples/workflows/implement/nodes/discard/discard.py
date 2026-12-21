#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `discard` node: exit 0 removed, 10 kept. An empty
`dir` ends a run that made no worktree yet: nothing is read or removed,
exit 0."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import NoReturn


def git_run(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    """Run a git command in `cwd`, capturing output, never raising."""
    return subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )


PREFIX = "KEEL_INPUT_"


def inputs() -> dict[str, str]:
    """Collect `KEEL_INPUT_<NAME>` variables as `{"<name>": value}` (lower-cased)."""
    return {
        name[len(PREFIX):].lower(): value
        for name, value in os.environ.items()
        if name.startswith(PREFIX) and len(name) > len(PREFIX)
    }


def artifacts() -> Path:
    """Return this run's `$KEEL_ARTIFACTS`, creating it if it is missing."""
    path = Path(os.environ["KEEL_ARTIFACTS"])
    path.mkdir(parents=True, exist_ok=True)
    return path


def emit(obj: dict, code: int = 0) -> NoReturn:
    """Print `obj` as the command's single JSON output line, then exit with `code`."""
    print(json.dumps(obj))
    sys.exit(code)


def read_json(path: Path) -> dict:
    """Read a JSON object from `path`."""
    with open(path) as stream:
        return json.load(stream)


KEPT = 10


def discard(root: Path, target: Path) -> dict:
    """Remove the run's worktree `target` from `root`'s repository.

    `git worktree remove` without `--force`: a worktree holding uncommitted
    or untracked work is kept, with git's reason in `error`.
    """
    done = git_run(root, "worktree", "remove", str(target))
    if done.returncode != 0:
        return {"removed": False, "dir": str(target), "error": done.stderr.strip()}
    return {"removed": True, "dir": str(target)}


def main() -> None:
    """The `discard` command: exit 0 removed, 10 kept. An empty
    `dir` ends a run that made no worktree yet: nothing is read or removed,
    exit 0."""
    inp = inputs()
    if not inp.get("dir", ""):
        emit({"removed": False, "dir": "", "reason": inp.get("reason", "")}, 0)
    facts = read_json(artifacts() / "facts.json")
    root = Path(facts["root"])
    result = {**discard(root, Path(inp.get("dir", ""))), "reason": inp.get("reason", "")}
    emit(result, 0 if result["removed"] else KEPT)


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"discard: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"discard: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
