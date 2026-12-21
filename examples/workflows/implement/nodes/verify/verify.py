#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `verify` node: the implement loop's cheap gate.

Runs in the run's worktree (`KEEL_WORKDIR`), reads `facts.json`,
`baseline.json`, `spec.json` and the optional `decisions.md` from the
artifacts, and holds the uncommitted change to its checks: the diff is
not empty, the suite holds against the baseline's red ids, every new
test is proven red at the base commit, the lint command passes, the
repository's own pre-commit hooks (`.pre-commit-config.yaml`) pass over the
changed files, and the change stays inside the spec's scope.
Writes `checks/verify.json` and prints the same object on every exit.
"""

from __future__ import annotations

import ast
import json
import os
import re
import shlex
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


# pre-commit names each hook that failed on the line below its result
HOOK_ID = re.compile(r"^- hook id: (\S+)\s*$")


def pre_commit() -> list[str]:
    """pre-commit from PATH, else through uvx."""
    return ["pre-commit"] if shutil.which("pre-commit") else ["uvx", "pre-commit"]


def failing_hooks(output: str) -> set[str]:
    """The ids of the hooks a pre-commit run reports as failed."""
    return {match.group(1) for line in output.splitlines() if (match := HOOK_ID.match(line))}


def configs(root: Path) -> list[str]:
    """The pre-commit configs a change is held to: the repository's own, when it has one."""
    return [CONFIG] if (root / CONFIG).is_file() else []


# machine-generated lockfiles a spec's dependency decision may touch
LOCKFILES = frozenset({"uv.lock", "poetry.lock", "Pipfile.lock"})


# directories the tools themselves write into a tree while a run is in
# flight; the change the spec plans never lives there
CACHE_DIRS = frozenset({".pytest_cache", "__pycache__", ".mypy_cache", ".ruff_cache"})


def is_build_output(path: str) -> bool:
    """A path under a tool's cache directory or an editable install's
    `*.egg-info`: written by the run's tools, never part of the change."""
    return any(part in CACHE_DIRS or part.endswith(".egg-info") for part in path.split("/"))


SKIP_MARK = re.compile(r"\b(?:skip|skipTest|xfail|skipif|expectedFailure)\b")


def is_test_file(path: str) -> bool:
    """A test file by convention: a `test_*` / `*_test` name, or a file
    under a `tests` / `test` directory."""
    parts = path.split("/")
    stem = parts[-1].rsplit(".", 1)[0]
    return (
        stem.startswith("test_")
        or stem.endswith("_test")
        or any(part in ("tests", "test") for part in parts[:-1])
    )


def _is_lockfile(path: str) -> bool:
    return path.split("/")[-1] in LOCKFILES


def changed(root: Path, base: str) -> list[tuple[str, str, bool]]:
    """Every changed path against `base`, as `(path, status, untracked)`.

    `git diff --name-status` reports the tracked side, staged and unstaged
    together; the untracked files git does not ignore follow as additions.
    Paths inside the tools' cache directories are dropped: the suite and
    the linters write there mid-run and the spec never plans them.
    """
    entries: list[tuple[str, str, bool]] = []
    listing = git_output("verify", root, "diff", "--name-status", "--no-renames", base)
    for line in listing.splitlines():
        status, _, path = line.partition("\t")
        if path:
            entries.append((path, status, False))
    untracked = git_output(
        "verify", root, "ls-files", "--others", "--exclude-standard"
    )
    for path in untracked.splitlines():
        if path and not is_build_output(path):
            entries.append((path, "A", True))
    return entries


def _base_text(root: Path, base: str, path: str) -> str:
    """The file's content at `base`, "" when the base does not have it."""
    if git_run(root, "cat-file", "-e", f"{base}:{path}").returncode != 0:
        return ""
    return git_output("verify", root, "show", f"{base}:{path}")


def _module(path: str) -> str:
    """The dotted module id of a python path, relative to its source
    root: src/mod.py → mod, lib/src/pkg/mod.py → pkg.mod.
    The root is the last `src/` directory in the path; a path without
    one is its own module id from the repository root. A package's
    `__init__.py` is the package: src/calc/__init__.py → calc."""
    parts = path.removesuffix(".py").split("/")
    for index in range(len(parts) - 1, -1, -1):
        if parts[index] == "src":
            parts = parts[index + 1 :]
            break
    if parts[-1] == "__init__":
        parts = parts[:-1]
    return ".".join(parts)


def _public_definitions(path: str, text: str) -> set[str]:
    """`module.name` of every top-level public def and class in `text`.

    A file that does not parse has no judgeable definitions."""
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return set()
    return {
        f"{_module(path)}.{node.name}"
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
        and not node.name.startswith("_")
    }


def is_surface(name: str, surfaces: set[str]) -> bool:
    """A surface lists `name`, or equals its trailing `module.function`
    (a spec may name the function inside its own module whatever the
    package layout above it is)."""
    return name in surfaces or any(
        name.endswith(f".{surface}") for surface in surfaces
    )


def _dotted(node: ast.expr) -> str:
    """`a.b.c` for a name or attribute chain, "" for anything else."""
    parts: list[str] = []
    while isinstance(node, ast.Attribute):
        parts.append(node.attr)
        node = node.value
    if isinstance(node, ast.Name):
        parts.append(node.id)
        return ".".join(reversed(parts))
    return ""


def _assertions(text: str) -> int:
    """The assertions of a test file: `assert` statements plus
    `raises(...)` checks. Falls back to raw `assert` lines when the file
    does not parse."""
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return sum(1 for line in text.splitlines() if "assert" in line)
    count = 0
    for node in ast.walk(tree):
        if isinstance(node, ast.Assert):
            count += 1
        elif isinstance(node, ast.Call):
            name = _dotted(node.func)
            if (
                name == "raises"
                or name.endswith(".raises")
                or name.startswith("self.assert")
            ):
                count += 1
    return count


def _skips(text: str) -> int:
    """The skip / xfail marks of a test file: decorator lines plus
    `pytest.skip` / `unittest.skip` calls."""
    count = 0
    for line in text.splitlines():
        stripped = line.lstrip()
        if SKIP_MARK.search(stripped) and (
            stripped.startswith("@")
            or "pytest.skip" in stripped
            or "unittest.skip" in stripped
            or "self.skipTest" in stripped
            or "pytestmark" in stripped
            or "mark.skip" in stripped
            or "mark.xfail" in stripped
        ):
            count += 1
    return count


def changed_lines(root: Path, base: str, entries: list[tuple[str, str, bool]]) -> int:
    """Additions plus removals against `base`; untracked files count
    every line they hold."""
    total = 0
    numstat = git_output("verify", root, "diff", "--numstat", "--no-renames", base)
    for line in numstat.splitlines():
        added, removed, path = line.split("\t", 2)
        if added == "-":
            continue  # a binary file
        if _is_lockfile(path):
            continue  # a machine-generated lockfile
        total += int(added) + int(removed)
    for path, _status, untracked in entries:
        if untracked and (root / path).is_file() and not _is_lockfile(path):
            total += len((root / path).read_text(errors="replace").splitlines())
    return total


def task_actions(spec: dict) -> dict[str, str]:
    """Each path the spec's tasks list, with its action."""
    return {
        file.get("path", ""): file.get("action", "")
        for task in spec.get("tasks", [])
        for file in task.get("files", [])
    }


def is_test(path: str, actions: dict[str, str]) -> bool:
    """A test file by convention, or by the spec's own `test` action
    (`actions` from `task_actions`), whatever its extension."""
    return is_test_file(path) or actions.get(path) == "test"


def scope_check(
    root: Path,
    base: str,
    spec: dict,
    entries: list[tuple[str, str, bool]] | None = None,
    max_lines: int = 0,
) -> list[str]:
    """Every way the uncommitted change steps outside the spec's scope.

    `entries` reuses a change list computed before the suite, lint and
    hooks ran — files those commands write mid-run (.coverage,
    .hypothesis) must never count as the change. `max_lines`, when set,
    replaces the forecast's cap once the review has asked for changes the
    forecast never planned.
    """
    entries = changed(root, base) if entries is None else entries
    problems: list[str] = []
    actions = task_actions(spec)
    has_dependency = bool(spec.get("dependencies"))

    # every changed file is a task file, or a lockfile behind a declared
    # dependency; a deletion is planned only by the action `delete`
    for path, status, _untracked in entries:
        if status == "D":
            if actions.get(path) == "delete":
                continue
            if is_test_file(path):
                problems.append(f"{path} deletes a test")
            else:
                problems.append(f"{path} is deleted but its action is not delete")
        elif not (
            path in actions or (has_dependency and _is_lockfile(path))
        ):
            problems.append(f"{path} is not a task file of the spec")

    # every new public definition is a surface; test files and files the
    # spec itself marks as tests are the proof, not the api
    surfaces = {surface["name"] for surface in spec.get("surfaces", [])}
    for path, status, _untracked in entries:
        if status == "D" or not path.endswith(".py"):
            continue
        if is_test(path, actions):
            continue
        current = (root / path).read_text(errors="replace")
        at_base = _base_text(root, base, path)
        new = _public_definitions(path, current) - _public_definitions(path, at_base)
        for name in sorted(new):
            if not is_surface(name, surfaces):
                problems.append(f"public definition {name} is not a surface of the spec")

    # an existing test keeps its assertions and stays unskipped; a test
    # file new to the change is new work, judged by the red proof instead
    for path, status, _untracked in entries:
        if status == "D" or not is_test_file(path):
            continue
        at_base = _base_text(root, base, path)
        if not at_base:
            continue
        current = (root / path).read_text(errors="replace")
        if _skips(current) > _skips(at_base):
            problems.append(f"{path} skips a test")
        if _assertions(current) < _assertions(at_base):
            problems.append(f"{path} loosens an existing test")

    # the concern stays one concern
    forecast = spec.get("forecast_lines") or 0
    cap = max(int(forecast * 1.5), max_lines)
    total = changed_lines(root, base, entries)
    if total > cap:
        why = (
            f"the {cap}-line concern limit, raised after the review asked for changes"
            if cap == max_lines
            else f"1.5 x forecast_lines {forecast}"
        )
        problems.append(f"changed lines {total} exceed {cap} ({why})")
    return problems


# One concern of at most 400 changed lines per run (settled decision 2).
# spec-check/spec_check.py holds the spec to the same limit
MAX_FORECAST = 400


# a confirmed finding at one of these severities blocks the iteration
BLOCKING = frozenset({"critical", "important"})


def join(findings: list[dict], verdicts: list[dict]) -> dict:
    """Join findings with their verdicts.

    Returns `{confirmed, unproven, accepted, blocking}`: `confirmed` holds
    each finding merged with its verdict (`verdict`, `severity`,
    `evidence`), `unproven` the findings no verdict confirmed, `accepted`
    the real findings whose risk a person's recorded decision accepted —
    listed, never blocking, so the loop does not argue with the person —
    and `blocking` the count of confirmed critical/important findings. A
    refuted finding is dropped; a verdict for a finding nobody reported is
    ignored.
    """
    by_id: dict[str, dict] = {}
    for verdict in verdicts:
        if isinstance(verdict, dict) and isinstance(verdict.get("id"), str):
            by_id.setdefault(verdict["id"], verdict)
    confirmed: list[dict] = []
    unproven: list[dict] = []
    accepted: list[dict] = []
    blocking = 0
    for finding in findings:
        verdict = by_id.get(finding.get("id")) if isinstance(finding.get("id"), str) else None
        if verdict is None or verdict.get("verdict") == "unproven":
            unproven.append(finding)
        elif verdict.get("verdict") == "accepted":
            accepted.append(
                {
                    **finding,
                    "verdict": "accepted",
                    "severity": verdict.get("severity"),
                    "evidence": verdict.get("evidence"),
                }
            )
        elif verdict.get("verdict") == "confirmed":
            entry = {
                **finding,
                "verdict": "confirmed",
                "severity": verdict.get("severity"),
                "evidence": verdict.get("evidence"),
            }
            confirmed.append(entry)
            if entry["severity"] in BLOCKING:
                blocking += 1
    return {"confirmed": confirmed, "unproven": unproven, "accepted": accepted, "blocking": blocking}


FAILING = 10


TAIL_LINES = 15


# an assertion failure in the run output: pytest's tracebacks print
# `E  <code> AssertionError` or `E  assert ...`
ASSERTION_LINE = re.compile(r"^E\s+.*(?:\bassert\b|\bAssertionError\b)")


# pytest's collection-error section header, and the two errors a test file
# raises at the base when it imports what the change adds
COLLECTING = re.compile(r"^_+ ERROR collecting (\S+) _+$")


MISSING_NAME = re.compile(r"^E\s+ImportError: cannot import name '(\w+)' from '([\w.]+)'")


MISSING_MODULE = re.compile(r"^E\s+ModuleNotFoundError: No module named '([\w.]+)'")


# exemption marker a `decisions.md` line may start with; record/record.py
# strips agents' lines by the same pattern
EXEMPT_LINE = re.compile(r"^\s*Test-Exempt:\s*(\S.*)$")


# pytest's result line, `== 12 passed, 1 skipped in 3.2s ==`: the counts are
# what a commit body's verification line quotes
RESULT_LINE = re.compile(r"^=*\s*(\d+ (?:passed|failed)\b.*?)(?: in [\d.]+s.*)?\s*=*$")


def suite_summary(output: str) -> str:
    """The counts of pytest's last result line, "" when it printed none."""
    for line in reversed(output.splitlines()):
        if match := RESULT_LINE.match(line.strip()):
            return match.group(1).strip()
    return ""


def _exempt(decisions: str) -> str:
    """The first `Test-Exempt: <reason>` decision's reason, "" when none."""
    for line in decisions.splitlines():
        match = EXEMPT_LINE.match(line)
        if match:
            return match.group(1)
    return ""


def _test_files(
    entries: list[tuple[str, str, bool]], spec: dict
) -> list[str]:
    """The test files of the change: test by convention or by the spec's
    own `test` action, whatever their extension; deleted files are never
    copied anywhere.
    """
    actions = task_actions(spec)
    return [
        path
        for path, status, _untracked in entries
        if status != "D" and is_test(path, actions)
    ]


def _proof_red_ids(
    text: str, test_files: list[str], baseline_red: set[str]
) -> list[str]:
    """The red ids that prove the work: under a copied test file, and
    not already red in the baseline — a failure elsewhere is not proof.
    """
    return [
        test_id
        for test_id in red_ids(text)
        if test_id not in baseline_red
        and any(test_id.startswith(f"{file}::") for file in test_files)
    ]


def _missing_surface_files(text: str, test_files: list[str], spec: dict) -> list[str]:
    """The copied test files that fail to collect at the base only because
    they import a name, or a module, the spec's `surfaces` add: the base
    lacking the new surface is the failure the change must remove."""
    surfaces = {surface["name"] for surface in spec.get("surfaces", [])}
    modules = {name.rsplit(".", 1)[0] for name in surfaces}
    found: list[str] = []
    current = ""
    for line in text.splitlines():
        header = COLLECTING.match(line)
        if header:
            current = header.group(1)
            continue
        name = MISSING_NAME.match(line)
        module = MISSING_MODULE.match(line)
        missing = (
            (name and is_surface(f"{name.group(2)}.{name.group(1)}", surfaces))
            or (module and is_surface(module.group(1), modules))
        )
        if missing and current in test_files and current not in found:
            found.append(current)
    return found


def _run_detached(
    root: Path,
    base: str,
    test_files: list[str],
    test_cmd: str,
    setup_cmd: str = "",
    env: dict | None = None,
) -> dict:
    """Run the new test files at `base` in a detached worktree.

    The worktree is created in a temporary directory next to the root's
    other worktrees (`git worktree add --detach`), the changed test
    files are copied onto it, the setup command prepares it as
    `workspace` did the run's own, and the test command runs there, on
    exactly the copied files. `output` is the whole run output,
    `summary` its tail.
    """
    parent = root.parent
    detached = parent / f".keelflow-red-{base[:7]}-{os.getpid()}"
    if detached.exists():
        git_run(root, "worktree", "remove", "--force", str(detached))
    added = git_run(
        root, "worktree", "add", "--detach", str(detached), base
    )
    if added.returncode != 0:
        return {
            "cmd": "",
            "code": None,
            "summary": "",
            "output": "",
            "error": added.stderr.strip(),
        }
    try:
        for path in test_files:
            source = root / path
            target = detached / path
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, target)
        if setup_cmd:
            setup = shell(setup_cmd, detached, env)
            if setup.returncode != 0:
                return {
                    "cmd": setup_cmd,
                    "code": setup.returncode,
                    "summary": tail(setup.stdout or setup.stderr, TAIL_LINES),
                    "output": "",
                    "error": f"setup exit {setup.returncode}: {tail(setup.stderr or setup.stdout, TAIL_LINES)}",
                }
        # pytest takes the files as arguments; the command's own
        # flags (`-q`, selection markers) stay
        cmd = f"{test_cmd} {' '.join(test_files)}"
        done = shell(cmd, detached, env)
        return {
            "cmd": cmd,
            "code": done.returncode,
            "summary": tail(done.stdout or done.stderr, TAIL_LINES),
            "output": done.stdout,
            "error": "",
        }
    finally:
        git_run(root, "worktree", "remove", "--force", str(detached))


def run(
    root: Path, facts: dict, baseline: dict, spec: dict, decisions: str
) -> dict:
    """Every check of the iteration over `root`'s uncommitted change.

    Returns `{ok, problems, detail}`; `detail` carries each check's own
    `{cmd, code, …}` record. Never raises for a failing
    check — a check that cannot run records why in `detail` instead.
    """
    problems: list[str] = []
    checks: dict[str, dict] = {}
    env = command_env(facts)
    base = git_output("verify", root, "rev-parse", "HEAD")
    # the change is enumerated before the suite, the proof, lint and the
    # hooks run: files those commands write (.coverage, .hypothesis)
    # are their output, never the change
    entries = changed(root, base)
    test_files = _test_files(entries, spec)

    if not entries:
        problems.append("diff is empty")

    # the suite: red ids outside the baseline fail; a non-zero exit with
    # no red id at all is a broken run, reported with its tail
    test_cmd = facts.get("test_cmd", "")
    if test_cmd:
        done = shell(test_cmd, root, env)
        red = red_ids(done.stdout)
        check = {
            "cmd": test_cmd,
            "code": done.returncode,
            "red": red,
            "summary": suite_summary(done.stdout),
        }
        checks["suite"] = check
        known = set(baseline.get("red", []))
        outside = [test_id for test_id in red if test_id not in known]
        if outside:
            problems.append(
                "suite: " + ", ".join(f"{t} is not in the baseline" for t in outside)
            )
        elif not red and done.returncode != 0:
            # the suite broke without naming a test: a collection error,
            # an import failure — the tail says which
            problems.append(
                f"suite: exit {done.returncode} with no test id — "
                f"{tail(done.stdout or done.stderr, TAIL_LINES) or 'no output'}"
            )

    # the red proof: the changed test files, copied onto the base commit,
    # fail with at least one assertion failure, or fail to collect because
    # the base lacks a surface the spec adds
    exempt = _exempt(decisions)
    if exempt:
        checks["red-proof"] = {"exempt": exempt}
    elif not entries:
        # nothing changed: the empty diff is already the problem
        checks["red-proof"] = {"skipped": "no change"}
    elif not test_files:
        # the spec's red-proof rule: a change without a test proves
        # nothing; only a decision may exempt it
        checks["red-proof"] = {"problem": "no test in the change"}
        problems.append("no test in the change")
    elif not test_cmd:
        checks["red-proof"] = {"skipped": "no test command"}
    else:
        proof = _run_detached(
            root, base, test_files, test_cmd, facts.get("setup_cmd", ""), env
        )
        known = set(baseline.get("red", []))
        red = _proof_red_ids(proof["output"], test_files, known)
        uncollected = _missing_surface_files(proof["output"], test_files, spec)
        checks["red-proof"] = {
            "cmd": proof["cmd"],
            "code": proof["code"],
            "red": red + uncollected,
            "summary": proof["summary"],
        }
        if proof.get("error"):
            problems.append(
                f"red proof: could not run at the base — {proof['error']}"
            )
        elif not (red or uncollected):
            problems.append(
                "red proof: no test of the change fails at the base commit "
                "outside the baseline — nothing about the change is proven"
            )
        elif not uncollected and not _assertion_failure(proof["output"]):
            problems.append(
                "red proof: the new tests fail at the base commit without "
                "an assertion failure (collection or import error)"
            )

    # the lint command
    lint_cmd = facts.get("lint_cmd", "")
    if lint_cmd:
        done = shell(lint_cmd, root, env)
        checks["lint"] = {"cmd": lint_cmd, "code": done.returncode}
        if done.returncode != 0:
            problems.append(
                f"lint: exit {done.returncode} — {tail(done.stdout or done.stderr, TAIL_LINES) or 'no output'}"
            )

    # the repository's own hooks over the changed files; a hook that already
    # failed with no change (the workspace's baseline) is no problem of this
    # change
    if not configs(root):
        checks["hooks"] = {"skipped": f"no {CONFIG}"}
    paths = [path for path, _status, _untracked in entries]
    known_red = set(baseline.get("hooks_red", []))
    for config in configs(root) if paths else []:
        name = "hooks"
        hook = shlex.join(pre_commit() + ["run", "--config", config, "--files", *paths])
        done = shell(hook, root, env)
        failed = failing_hooks(done.stdout or "")
        new = done.returncode != 0 and bool(failed - known_red or not failed)
        record = {"ok": not new, "cmd": hook, "code": done.returncode}
        if failed & known_red:
            record["pre_existing"] = sorted(failed & known_red)
        checks[name] = record
        if new:
            ids = ", ".join(sorted(failed - known_red)) or f"exit {done.returncode}"
            problems.append(
                f"{name}: {ids} fails — {tail(done.stdout or done.stderr, TAIL_LINES) or 'no output'}"
            )

    # the spec's scope rules, over the same pre-command change list
    scope_problems = scope_check(
        root,
        base,
        spec,
        entries,
        max_lines=MAX_FORECAST if _review_asked_for_changes() else 0,
    )
    checks["scope"] = {"problems": scope_problems}
    for problem in scope_problems:
        problems.append(f"scope: {problem}")

    result = {
        "ok": not problems,
        "problems": problems,
        "detail": {"checks": checks},
    }
    write_json(artifacts() / "checks" / "verify.json", result)
    return result


def _review_asked_for_changes() -> bool:
    """Whether an earlier iteration's review blocked: its files, as
    settle last wrote them, hold a confirmed critical/important
    finding. Fixes it demands were never in the forecast."""
    directory = artifacts() / "review"
    if not (directory / "findings.json").is_file() or not (directory / "verdicts.json").is_file():
        return False
    joined = join(
        read_json(directory / "findings.json").get("findings", []),
        read_json(directory / "verdicts.json").get("verdicts", []),
    )
    return joined["blocking"] > 0


def _assertion_failure(text: str) -> bool:
    """Whether the run output shows an assertion failure.

    The proof holds when the output names an `AssertionError`, shows an
    `assert` statement line (pytest's `> assert …` source line), or shows
    an `E  ` line holding an `assert`.
    Import and collection errors print none of these.
    """
    for line in text.splitlines():
        if "AssertionError" in line or "assert " in line:
            return True
        if ASSERTION_LINE.match(line):
            return True
    return False


def main() -> None:
    """The `verify` command: json on stdout on every path."""
    out = artifacts()
    try:
        facts = read_json(out / "facts.json")
        baseline = read_json(out / "baseline.json")
        spec = read_json(out / "spec.json")
        decisions = (
            (out / "decisions.md").read_text()
            if (out / "decisions.md").is_file()
            else ""
        )
        root = Path(
            os.environ.get("KEEL_WORKDIR") or facts.get("root") or os.getcwd()
        )
        result = run(root, facts, baseline, spec, decisions)
    except Exception as error:
        result = {
            "ok": False,
            "problems": [f"verify: {type(error).__name__}: {error}"],
            "detail": {},
        }
        write_json(out / "checks" / "verify.json", result)
        emit(result, FAILING)
    emit(result, 0 if result["ok"] else FAILING)


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"verify: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"verify: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
