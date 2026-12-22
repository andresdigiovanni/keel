#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""resolve: the target text as a repository, a base and a head, verified with git.

The same file serves review, pbt and mutation; keep the copies identical
(examples/workflows/test_examples.py holds them to it).

A target is `[<location>][#<range>]`:

- `<location>`: a path to a git repository on this machine (a linked
  worktree included), or a git URL (`https://…`, `ssh://…`, `git@host:…`,
  `file://…`), cloned into `$KEEL_ARTIFACTS/repo` with every push refused.
  Left out, the repository the run was launched in.
- `<range>`: `<base>..<head>`, what `head` adds since its merge base with
  `base` (a branch of a cloned URL is read as `origin/<branch>`); or `all`,
  the whole repository at `HEAD` against the empty tree, where the
  `allow_all` input is `true`. Left out: a path's uncommitted change
  (`base` `HEAD`, `head` empty); a URL's whole repository, where allowed.

A bare `<base>..<head>` that names no existing path is a range in the
launch repository. A forge's pull request is not read: fetch its branch
(`git fetch origin pull/123/head:pr-123`) and give the refs.

Prints `{repo, base, head, reason}`. Exit 0 `done`; exit 10 `blocked`, with
`reason` and the other fields empty, for a target that names no change this
resolver can verify. Standard library only.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import NoReturn

BLOCKED = 10

URL = re.compile(r"^(?:[a-z][a-z0-9+.-]*://|[\w.-]+@[\w.-]+:)", re.I)
RANGE = re.compile(r"^(?P<base>[^\s.][^\s]*?)\.\.(?P<head>[^\s.][^\s]*)$")

USAGE = ("give a change: a repository path (its uncommitted change), `<base>..<head>`, "
         "`<path or git URL>#<base>..<head>`")


class Blocked(Exception):
    """A target this resolver refuses; its message is the reason."""


def git(root: Path | None, *args: str) -> str:
    """git's stdout, stripped; a failure raises Blocked with git's error."""
    command = ["git", *(["-C", str(root)] if root else []), *args]
    done = subprocess.run(command, capture_output=True, text=True, check=False)
    if done.returncode != 0:
        raise Blocked(f"git {' '.join(args)}: {done.stderr.strip() or f'exit {done.returncode}'}")
    return done.stdout.strip()


def toplevel(path: Path) -> Path:
    return Path(git(path, "rev-parse", "--show-toplevel"))


def split(target: str, launch: Path) -> tuple[str, str | None]:
    """`(location, range)`: the text before and after the last `#`; a bare
    range or a bare location alone."""
    text = target.strip()
    if "#" in text and not text.startswith("#"):
        location, _, range_ = text.rpartition("#")
        return location.strip(), range_.strip()
    if text.startswith("#"):
        return "", text[1:].strip()
    if not URL.match(text) and not (launch / Path(text).expanduser()).exists() and RANGE.match(text):
        return "", text
    return text, None


def clone(url: str, into: Path) -> Path:
    """A read-only clone of `url` at `into`: reused when it is already one of
    `url`, every push refused."""
    if (into / ".git").is_dir():
        if git(into, "remote", "get-url", "origin") != url:
            raise Blocked(f"{into} already holds a clone of another repository")
        git(into, "fetch", "--quiet", "origin")
    else:
        into.parent.mkdir(parents=True, exist_ok=True)
        git(None, "clone", "--quiet", url, str(into))
    git(into, "remote", "set-url", "--push", "origin", "no-push")
    return into


def ref(repo: Path, name: str, cloned: bool) -> str:
    """`name` as a commit-ish the repository has: a cloned repository's
    branch is `origin/<name>`."""
    if cloned and not name.startswith("origin/"):
        remote = f"origin/{name}"
        if subprocess.run(["git", "-C", str(repo), "rev-parse", "--verify", "--quiet", f"{remote}^{{commit}}"],
                          capture_output=True, check=False).returncode == 0:
            return remote
    git(repo, "rev-parse", "--verify", "--quiet", f"{name}^{{commit}}")
    return name


def resolve(target: str, launch: Path, artifacts: Path, allow_all: bool) -> dict:
    location, range_ = split(target, launch)
    cloned = bool(location) and bool(URL.match(location))
    if cloned:
        repo = clone(location, artifacts / "repo")
    elif location:
        path = Path(location).expanduser()
        if not path.is_absolute():
            path = launch / path
        if not path.exists():
            raise Blocked(f"{location}: no such path. {USAGE}")
        repo = toplevel(path)
    else:
        repo = toplevel(launch)
    if range_ is None:
        range_ = "all" if cloned else ""
    if range_ == "all":
        if not allow_all:
            raise Blocked(f"a whole repository is not a change to audit. {USAGE}")
        git(repo, "rev-parse", "--verify", "--quiet", "HEAD^{commit}")
        empty = git(repo, "hash-object", "-t", "tree", "/dev/null")
        return {"repo": str(repo), "base": empty, "head": "HEAD", "reason": ""}
    if range_ == "":
        git(repo, "rev-parse", "--verify", "--quiet", "HEAD^{commit}")
        return {"repo": str(repo), "base": "HEAD", "head": "", "reason": ""}
    match = RANGE.match(range_.replace("...", ".."))
    if not match:
        raise Blocked(f"{range_!r} is no range. {USAGE}")
    base = ref(repo, match["base"], cloned)
    head = ref(repo, match["head"], cloned)
    git(repo, "merge-base", base, head)
    return {"repo": str(repo), "base": base, "head": head, "reason": ""}


def emit(obj: dict, code: int = 0) -> NoReturn:
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    target = os.environ.get("KEEL_INPUT_TARGET", "")
    allow_all = os.environ.get("KEEL_INPUT_ALLOW_ALL", "false").strip().lower() == "true"
    launch = Path(os.environ.get("KEEL_WORKDIR") or os.getcwd())
    artifacts = Path(os.environ["KEEL_ARTIFACTS"])
    try:
        result = resolve(target, launch, artifacts, allow_all)
    except Blocked as blocked:
        emit({"repo": "", "base": "", "head": "", "reason": str(blocked)}, BLOCKED)
    emit(result)


if __name__ == "__main__":
    main()
