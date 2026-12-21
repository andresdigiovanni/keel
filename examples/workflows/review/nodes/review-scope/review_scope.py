#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""review-scope: the change under review and the frozen tree the reviewers read it in.

The change is what `head` adds over `base`. With `head` empty (the default)
it is the working tree — committed, staged, unstaged and untracked — against
`base` (default `HEAD`: the uncommitted change), of the repository `repo`
names when set, else the one the run was launched in. With `head` set it is
`head` against its merge base with `base`, taken from the same repository.

Either way the reviewers read the change in a fresh `keel-review-*`
directory under the system's temporary directory, which review-settle
removes once the review is settled: `code/`, a copy of the tree as the
change leaves it (no `.git` in it; the working tree without its caches, or
the files `head` names), `change.patch`, the diff against `base` frozen when
the copy was made, and `untracked.txt`, the untracked files the change
includes. The repository and its checkout are never touched.

Prints `{output, dir, repo, base, head, change, untracked, reason}`:
`output` the directory to review in, `dir` the same (the copy's parent),
`repo` the repository the change is in (its whole history stays readable
there, read-only), `base` the commit the change is diffed against, `head`
the reviewed commit ("" for the working tree), `change` the frozen patch,
`untracked` the untracked list. Exit 0 `some`; exit 10 `none` with a
`reason` when there is no change; a git failure (no repository, an unknown
`base` or `head`) exits 2 with git's error. Standard library only.
"""

from __future__ import annotations

import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

NONE = 10

# directories tools write into a tree while it is worked on: untracked, they
# are no change — one set for the untracked list and the copy alike
CACHE_DIRS = frozenset({".pytest_cache", "__pycache__", ".mypy_cache", ".ruff_cache"})

# directories a checkout grows that are no part of the change under review
SKIPPED_DIRS = frozenset({".venv", "node_modules"})


class GitError(Exception):
    """A git command that failed; its message is git's own."""


class ScopeError(Exception):
    """A review-resolve output the review refuses: its message says what was refused."""


def git(root: Path, *args: str) -> str:
    done = subprocess.run(["git", *args], cwd=root, capture_output=True, check=False)
    if done.returncode != 0:
        error = done.stderr.decode(errors="replace").strip()
        raise GitError(f"git {' '.join(args)} failed: {error}")
    return done.stdout.decode(errors="replace").strip()


def commit(root: Path, ref: str) -> str:
    return git(root, "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}")


def changed(root: Path, *args: str) -> bool:
    """True when `git diff --quiet <args>` finds a difference."""
    done = subprocess.run(["git", "diff", "--quiet", *args], cwd=root,
                          capture_output=True, check=False)
    if done.returncode not in (0, 1):
        raise GitError(f"git diff --quiet {' '.join(args)} failed: "
                       f"{done.stderr.decode(errors='replace').strip()}")
    return done.returncode == 1


def merge_base(root: Path, base: str, head: str) -> str:
    """The commit `head` left `base` at; git exits 1 with nothing on stderr
    when the two share no history."""
    old, new = commit(root, base), commit(root, head)
    done = subprocess.run(["git", "merge-base", old, new], cwd=root,
                          capture_output=True, check=False)
    if done.returncode != 0:
        if done.returncode == 1 and not done.stderr.strip():
            raise GitError(f"no common ancestor between {base} and {head}")
        raise GitError(f"git merge-base {base} {head} failed: "
                       f"{done.stderr.decode(errors='replace').strip()}")
    return done.stdout.decode().strip()


def diff(root: Path, *args: str) -> bytes:
    """The binary diff of the change, its failure a git error, not an empty patch."""
    done = subprocess.run(["git", "diff", "--binary", *args], cwd=root,
                          capture_output=True, check=False)
    if done.returncode != 0:
        raise GitError(f"git diff --binary {' '.join(args)} failed: "
                       f"{done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def untracked(root: Path) -> list[str]:
    listing = git(root, "ls-files", "--others", "--exclude-standard", "-z").split("\0")
    return [
        path for path in listing
        if path and not skipped(path)
    ]


def skipped(path: str) -> bool:
    """A path the freeze leaves out: caches, virtual environments and the
    like — untracked, they are no change, and the copy holds none of them."""
    return any(part in CACHE_DIRS or part in SKIPPED_DIRS or part.endswith(".egg-info")
               for part in path.split("/"))


def copy_tree(source: Path, into: Path) -> None:
    """The working tree as the change leaves it, what the freeze skips excluded."""
    def skip(_directory: Path, names: list[str]) -> list[str]:
        return [name for name in names
                if name in CACHE_DIRS or name in SKIPPED_DIRS or name == ".git" or name.endswith(".egg-info")]
    shutil.copytree(source, into, ignore=skip, symlinks=True)


def archive(root: Path, ref: str, into: Path) -> None:
    """The files `ref` names, unpacked into a plain directory; a tar that
    cannot be extracted safely is a git failure, not a crash."""
    done = subprocess.run(["git", "archive", ref], cwd=root,
                          capture_output=True, check=False)
    if done.returncode != 0:
        raise GitError(done.stderr.decode(errors="replace").strip())
    try:
        with tarfile.open(fileobj=io.BytesIO(done.stdout)) as tar:
            tar.extractall(into, filter="data")
    except tarfile.TarError as error:
        raise GitError(f"git archive {ref} could not be extracted: {error}") from error


def empty_tree(root: Path) -> str:
    """The repository's own hash of the empty tree: a base naming it diffs
    against nothing, so every file the head has is new (sha1 or sha256)."""
    return git(root, "hash-object", "-t", "tree", os.devnull).strip()


def emit(obj: dict, code: int = 0) -> None:
    print(json.dumps(obj))
    sys.exit(code)


def none(reason: str) -> None:
    emit({"output": "", "dir": "", "repo": "", "base": "", "head": "",
          "change": "", "untracked": "", "reason": reason}, NONE)


def main() -> None:
    given = os.environ.get("KEEL_INPUT_REPO") or ""
    start = Path(given or os.environ.get("KEEL_WORKDIR") or os.getcwd())
    base = os.environ.get("KEEL_INPUT_BASE") or "HEAD"
    head = os.environ.get("KEEL_INPUT_HEAD") or ""
    root = start
    tree: Path | None = None
    old = new = ""
    try:
        if given and not start.is_dir():
            raise ScopeError(f"the repository given by review-resolve, {start}, does not exist")
        root = Path(git(start, "rev-parse", "--show-toplevel"))
        if not head:
            old = commit(root, base)
            files = untracked(root)
            if not changed(root, old) and not files:
                none(f"no change against {base}")
            tree = Path(tempfile.mkdtemp(prefix="keel-review-"))
            copy_tree(root, tree / "code")
            patch = diff(root, old)
        else:
            new = commit(root, head)
            old = base if base == empty_tree(root) else merge_base(root, base, head)
            if not changed(root, old, new):
                none(f"{head} adds nothing over {base}")
            files = []
            tree = Path(tempfile.mkdtemp(prefix="keel-review-"))
            archive(root, new, tree / "code")
            patch = diff(root, old, new)
        (tree / "change.patch").write_bytes(patch)
        (tree / "untracked.txt").write_text("\n".join(files))
    except (GitError, ScopeError, OSError) as error:
        if tree is not None and tree.exists():
            shutil.rmtree(tree, ignore_errors=True)
        print(f"review-scope: {error}", file=sys.stderr)
        emit({"output": "", "dir": "", "repo": "", "base": "", "head": "",
              "change": "", "untracked": "", "reason": str(error)}, 2)
    emit({"output": str(tree), "dir": str(tree), "repo": str(root), "base": old,
          "head": new, "change": str(tree / "change.patch"), "untracked": str(tree / "untracked.txt"),
          "reason": ""})


if __name__ == "__main__":
    main()
