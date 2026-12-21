#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""mutation-scope: the changed Python files, and the copy mutmut runs in.

The change is what `head` adds over its merge base with `base`, read from git
alone; with `head` empty (the default), the working tree (untracked files
included) against `base` (default `HEAD`). Its files are the `.py` files it
adds or changes outside the tests (a `test_*`/`*_test` name, or under a
`tests`/`test` directory).

With none, exit 10 `none`: there is nothing to mutate. Otherwise the code is
copied to `code` in a fresh `mutation-*` directory under the system's temporary
directory (the working tree without `.git`, `.venv`, `node_modules` or tool
caches, or `head`'s tree from `git archive`), the run's output directory,
which mutation-settle removes: the repository is never touched, and a linked
worktree copies as well as a clone. Prints `{output, dir, repo, base, files,
reason}`; a git failure exits 2 with git's error. Standard library only.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

NONE = 10
SKIPPED = frozenset({".git", ".venv", "node_modules", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"})


class GitError(Exception):
    """A git command that failed; its message is git's own."""


class ScopeError(Exception):
    """A mutation-resolve output the run refuses: its message says what was refused."""


def git(root: Path, *args: str) -> str:
    done = subprocess.run(["git", *args], cwd=root, capture_output=True, check=False)
    if done.returncode == 1 and args[0] == "merge-base" and not done.stderr.strip():
        raise GitError(f"no common ancestor between {os.environ.get('KEEL_INPUT_BASE') or 'HEAD'} and "
                       f"{os.environ.get('KEEL_INPUT_HEAD')}")
    if done.returncode != 0:
        raise GitError(f"git {' '.join(args)} failed: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout.decode(errors="replace")


def paths(root: Path, *args: str) -> list[str]:
    return [path for path in git(root, *args, "-z").split("\0") if path]


def is_test(path: str) -> bool:
    parts = path.split("/")
    stem = parts[-1].removesuffix(".py")
    return stem.startswith("test_") or stem.endswith("_test") or any(p in ("tests", "test") for p in parts[:-1])


def emit(obj: dict, code: int = 0) -> None:
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    given = os.environ.get("KEEL_INPUT_REPO") or ""
    start = Path(given or os.environ.get("KEEL_WORKDIR") or os.getcwd())
    base = os.environ.get("KEEL_INPUT_BASE") or "HEAD"
    head = os.environ.get("KEEL_INPUT_HEAD") or ""
    root = start
    try:
        if given and not start.is_dir():
            raise ScopeError(f"the repository given by mutation-resolve, {start}, does not exist")
        root = Path(git(start, "rev-parse", "--show-toplevel").strip())
        if head:
            old = git(root, "merge-base", f"{base}^{{commit}}", f"{head}^{{commit}}").strip()
            changed = paths(root, "diff", "--name-only", "--no-renames", "--diff-filter=d", old, head)
        else:
            old = git(root, "rev-parse", "--verify", "--end-of-options", f"{base}^{{commit}}").strip()
            changed = paths(root, "diff", "--name-only", "--no-renames", "--diff-filter=d", old)
            changed += paths(root, "ls-files", "--others", "--exclude-standard")
        files = sorted({p for p in changed if p.endswith(".py") and not is_test(p)
                        and not SKIPPED.intersection(p.split("/"))})
        if not files:
            emit({"output": "", "dir": "", "repo": str(root), "base": "", "files": [],
                  "reason": "the change touches no Python file outside the tests"}, NONE)
        output = Path(tempfile.mkdtemp(prefix="mutation-"))
        copy = output / "code"
        if head:
            copy.mkdir()
            archive = subprocess.Popen(["git", "archive", head], cwd=root, stdout=subprocess.PIPE)
            extract = subprocess.run(["tar", "-x", "-C", str(copy)], stdin=archive.stdout, check=False)
            archive.stdout.close()
            if archive.wait() != 0 or extract.returncode != 0:
                raise GitError(f"git archive {head} could not be extracted")
        else:
            shutil.copytree(root, copy, symlinks=True, ignore=lambda _d, names: SKIPPED.intersection(names))
    except (GitError, ScopeError, OSError) as error:
        print(f"mutation-scope: {error}", file=sys.stderr)
        emit({"output": "", "dir": "", "repo": str(root), "base": "", "files": [], "reason": str(error)}, 2)
    emit({"output": str(output), "dir": str(copy), "repo": str(root), "base": old, "files": files, "reason": ""})


if __name__ == "__main__":
    main()
