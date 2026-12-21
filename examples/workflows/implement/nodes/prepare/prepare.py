#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `prepare` node: the request, the repository's facts, commands and branch.

Writes `request.md` (the `request` input, or the file it names) and
`facts.json` (the repository root, its default branch, the run's `ref` and
branch, and the test, lint and setup commands: each input that is set, else
detected). Exits 12 (`unsupported`) for an empty request or a repository
without `pyproject.toml`: the workflow builds Python repositories with uv only.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import NoReturn


def git_run(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    """Run a git command in `cwd`, capturing output, never raising."""
    return subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )


def git_has_origin(cwd: Path) -> bool:
    return git_run(cwd, "remote", "get-url", "origin").returncode == 0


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


def write_json(path: Path, obj) -> None:
    """Write `obj` as JSON to `path`, creating parent directories."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as stream:
        json.dump(obj, stream, indent=2)
        stream.write("\n")


WORD = re.compile(r"[a-z0-9]+")


UNSUPPORTED = 12


KNOWN_BRANCHES = ("main", "master", "dev")


def default_branch(cwd: Path) -> str:
    """The branch `origin` publishes as `HEAD`.

    `origin/HEAD` when set, else the remote's symref (`ls-remote --symref`);
    when the remote is unreachable, a local `origin/<main|master|dev>` ref
    that exists. Without an origin, the local `HEAD`; with an origin but
    nothing naming its default branch, exit 2.
    """
    if git_has_origin(cwd):
        resolved = git_run(cwd, "rev-parse", "--abbrev-ref", "origin/HEAD")
        if resolved.returncode == 0 and resolved.stdout.strip() != "origin/HEAD":
            return resolved.stdout.strip().removeprefix("origin/")
        ls_remote = git_run(cwd, "ls-remote", "--symref", "origin", "HEAD")
        for line in ls_remote.stdout.splitlines():
            if line.startswith("ref: "):
                return line.split()[1].removeprefix("refs/heads/")
        for name in KNOWN_BRANCHES:
            if git_run(cwd, "rev-parse", "--verify", "--quiet", f"refs/remotes/origin/{name}").returncode == 0:
                return name
        print(
            "prepare: origin has no default branch "
            "(no origin/HEAD, no remote HEAD, no origin/main|master|dev ref)",
            file=sys.stderr,
        )
        sys.exit(2)
    return git_output("prepare", cwd, "rev-parse", "--abbrev-ref", "HEAD")


def detect(cwd: Path) -> dict:
    """uv commands for a `pyproject.toml` project, locked when `uv.lock`
    exists. Anything missing stays `""`.
    """
    if (cwd / "pyproject.toml").is_file():
        return _python_commands(cwd, locked=(cwd / "uv.lock").is_file())
    return {"test_cmd": "", "lint_cmd": "", "setup_cmd": ""}


def _python_commands(cwd: Path, locked: bool) -> dict:
    """uv commands for a python project. Locked: `uv sync --frozen` and
    `uv run`. Unlocked: a `.venv` filled by `uv pip install` and
    `uv run --no-sync`, so no lockfile appears in the change. Lint is
    ruff only where the project declares or configures ruff."""
    project = _pyproject(cwd / "pyproject.toml")
    if locked:
        run = "uv run"
        setup = "uv sync --frozen --all-extras"
    else:
        run = "uv run --no-sync"
        groups = "".join(
            f" --group {name}" for name in project.get("dependency-groups", {})
        )
        setup = (
            "uv venv -q && uv pip install -q -e . -r pyproject.toml"
            f" --all-extras{groups} pytest"
        )
    lint = ""
    if _declares_ruff(project):
        lint = f"{run} ruff check ."
    elif "ruff" in project.get("tool", {}) or any(
        (cwd / name).is_file() for name in ("ruff.toml", ".ruff.toml")
    ):
        lint = "uvx ruff check ."
    return {"test_cmd": f"{run} pytest -q", "lint_cmd": lint, "setup_cmd": setup}


def _pyproject(path: Path) -> dict:
    try:
        with open(path, "rb") as stream:
            return tomllib.load(stream)
    except (OSError, tomllib.TOMLDecodeError):
        return {}


def _declares_ruff(project: dict) -> bool:
    """ruff is a requirement in any of the project's dependency lists."""
    table = project.get("project", {})
    lists = [table.get("dependencies", [])]
    lists += table.get("optional-dependencies", {}).values()
    lists += project.get("dependency-groups", {}).values()
    lists.append(project.get("tool", {}).get("uv", {}).get("dev-dependencies", []))
    return any(
        isinstance(entry, str) and re.match(r"ruff(?![\w.-])", entry.strip())
        for entries in lists
        for entry in entries
    )


COMMANDS = ("test_cmd", "lint_cmd", "setup_cmd")


def commands_for(cwd: Path, given: dict[str, str]) -> dict:
    """The test, lint and setup commands: each one `given` sets (stripped),
    else the detected one."""
    detected = detect(cwd)
    return {name: (given.get(name) or "").strip() or detected[name] for name in COMMANDS}


def slug(text: str) -> str:
    """The words of `text` as a lowercase dash-joined slug, at most 40 chars,
    no trailing dash."""
    joined = "-".join(WORD.findall(text.lower()))
    return joined[:40].rstrip("-")


def branch_name(given: str, ref: str, request: str) -> str:
    """`given` when set; else `keel/<slug>` of the ref and the request's
    first line, `keel/change` when neither has an ASCII word."""
    if given.strip():
        return given.strip()
    first = next((line for line in request.splitlines() if line.strip()), "")
    body = slug(f"{ref} {first}")
    return f"keel/{body or 'change'}"


def request_text(text: str) -> str:
    """The request: the file `text` names when it is one, else `text` itself."""
    stripped = text.strip()
    if stripped and "\n" not in stripped and len(stripped) < 4096:
        path = Path(stripped).expanduser()
        if path.is_file():
            return path.read_text()
    return text


def facts(root: Path, inp: dict[str, str], request: str) -> dict:
    """The `facts.json` for one run: repository, default branch, ref, branch
    and commands, every fact read from the repository root `root`."""
    ref = inp.get("ref", "").strip()
    return {
        "root": str(root),
        "default_branch": default_branch(root),
        "ref": ref,
        "branch": branch_name(inp.get("branch", ""), ref, request),
        **commands_for(root, inp),
    }


def main(inp: dict[str, str] | None = None) -> None:
    inp = inputs() if inp is None else inp
    out = artifacts()
    cwd = Path(os.environ.get("KEEL_WORKDIR") or os.getcwd())
    root = Path(git_output("prepare", cwd, "rev-parse", "--show-toplevel"))
    request = request_text(inp.get("request", ""))
    if not request.strip():
        emit({"reason": "the request is empty: give the change to build as text or a file"}, UNSUPPORTED)
    if not (root / "pyproject.toml").is_file():
        emit(
            {"reason": f"{root} has no pyproject.toml: implement builds Python repositories with uv only"},
            UNSUPPORTED,
        )
    result = facts(root, inp, request)
    (out / "request.md").write_text(request.rstrip("\n") + "\n")
    write_json(out / "facts.json", result)
    emit(result)


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"prepare: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"prepare: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
