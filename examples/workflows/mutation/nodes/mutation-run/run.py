#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""mutation-run: mutmut on the scoped files of the copy, and every mutant's status.

In the copy (`dir`), the repository's mutmut settings are read where mutmut
reads them, `[tool.mutmut]` of `pyproject.toml`, else `[mutmut]` of
`setup.cfg`, from the files as the repository had them (kept aside in
`output`, so a rerun never takes the scope a first run wrote for the
repository's own). The scope is written back where the settings came from
(`pyproject.toml` when there were none): `only_mutate` the scoped files those
settings let mutmut mutate, and `source_paths`, when the settings name none,
the top-level directories of those files (mutmut's own guess would look for a
directory named like the copy). Without settings, `tests/` is the test
selection when it exists.

The environment is built in the copy whatever the repository declares: `uv
sync --frozen --all-extras` with `uv.lock`, else `uv venv` and `uv pip install
-e .` with its extras and dependency groups; then mutmut 3.10.0 and pytest are
installed into it. `mutmut run` runs in its own process group, stopped past
`max_minutes` (at most 60, so the step's own limit never stops it first). Every
mutant's status is read from `mutants/<file>.meta`, and each surviving
mutant's diff from `mutmut show`.

Prints `{state, reason, configured, score, files, mutants, survivors,
unjudged, notes}`: `mutants` counts per status, `score` the killed share
(timeouts and type-check catches count as killed; skipped and unchecked
mutants count for nothing), `survivors` `[{name, file, diff}]`, at most 25,
`unjudged` the surviving mutants past them. Exits 0 `done`, 10 `timeout`, 11
`failed_env` (the settings cannot be rewritten, a setup command or mutmut
failed; `reason` says which), 12 `nothing` (no scoped file is mutable).
Standard library only.
"""

from __future__ import annotations

import configparser
import fnmatch
import json
import os
import posixpath
import re
import shutil
import signal
import subprocess
import sys
import tomllib
from collections import Counter
from pathlib import Path

TIMEOUT = 10
FAILED_ENV = 11
NOTHING = 12
MUTMUT = "mutmut==3.10.0"
MAX_SURVIVORS = 25
MAX_MINUTES = 60
TAIL = 30

# mutmut's status_by_exit_code (mutmut/stats.py, unchanged from 3.8.1 through 3.10.0)
STATUS: dict[int | None, str] = {
    1: "killed", 3: "killed", 0: "survived", 5: "no tests", 33: "no tests",
    2: "check was interrupted by user", None: "not checked", 34: "skipped",
    35: "suspicious", 36: "timeout", 37: "caught by type check",
    -24: "timeout", 24: "timeout", 152: "timeout", 255: "timeout",
    -11: "segfault", -9: "segfault",
}
KILLED = frozenset({"killed", "timeout", "caught by type check"})
UNCOUNTED = frozenset({"skipped", "not checked"})
SURVIVING = ("survived", "no tests")
# the setup.cfg keys mutmut reads as lists (configuration.py, 3.8.1)
LIST_KEYS = frozenset({"source_paths", "paths_to_mutate", "tests_dir", "pytest_add_cli_args",
                       "pytest_add_cli_args_test_selection", "only_mutate", "do_not_mutate",
                       "do_not_mutate_patterns", "also_copy"})
SECTION = re.compile(r"^\s*\[\s*tool\s*\.\s*mutmut\s*\]\s*(#.*)?$")
HEADER = re.compile(r"^\s*\[")


# the repository's settings


def _kept(copy: Path, output: Path, name: str) -> Path:
    """`name` as the repository had it, kept aside in `output` the first time."""
    kept = output / "original" / name
    if not kept.exists():
        kept.parent.mkdir(parents=True, exist_ok=True)
        source = copy / name
        kept.write_text(source.read_text() if source.is_file() else "")
    return kept


def read_setup_cfg(path: Path) -> dict | None:
    """The `[mutmut]` section of a `setup.cfg`, lists split as mutmut splits them."""
    parser = configparser.ConfigParser()
    parser.read_string(path.read_text() if path.is_file() else "")
    if not parser.has_section("mutmut"):
        return None
    return {key: [line for line in value.split("\n") if line] if key in LIST_KEYS else value
            for key, value in parser.items("mutmut")}


def settings(copy: Path, output: Path) -> tuple[dict | None, str]:
    """The repository's mutmut settings and the file they come from, where
    mutmut looks: `[tool.mutmut]` of `pyproject.toml`, else `[mutmut]` of
    `setup.cfg`; `(None, "")` without either."""
    project = tomllib.loads(_kept(copy, output, "pyproject.toml").read_text())
    if "mutmut" in project.get("tool", {}):
        return dict(project["tool"]["mutmut"]), "pyproject.toml"
    section = read_setup_cfg(_kept(copy, output, "setup.cfg"))
    if section is not None:
        return section, "setup.cfg"
    return None, ""


def _matches(path: str, patterns: list[str]) -> bool:
    return any(fnmatch.fnmatch(path, pattern) for pattern in patterns)


def _under(path: str, roots: list[str]) -> bool:
    return any(path == root or path.startswith(root + "/") for root in (posixpath.normpath(r) for r in roots))


def table(found: dict | None, files: list[str], root: Path) -> tuple[dict, list[str], bool]:
    """The settings to write in the copy, the scoped files they mutate, and
    whether the repository configured mutmut. Configured settings keep every
    key; their `source_paths`, `only_mutate` and `do_not_mutate` narrow the
    scope, as mutmut's `should_mutate` reads them."""
    configured = found is not None
    result = dict(found or {})
    roots = result.get("source_paths") or result.get("paths_to_mutate") or []
    allowed = result.get("only_mutate") or []
    denied = result.get("do_not_mutate") or []
    kept = sorted(
        path for path in files
        if (not roots or _under(path, roots))
        and (not allowed or _matches(path, allowed))
        and not _matches(path, denied)
    )
    if not roots:
        result["source_paths"] = sorted({path.split("/", 1)[0] for path in kept})
    if not configured and (root / "tests").is_dir():
        result["pytest_add_cli_args_test_selection"] = ["tests"]
    result["only_mutate"] = kept
    return result, kept, configured


# writing them where mutmut reads them


def _toml_value(value: object) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return repr(value)
    if isinstance(value, str):
        return json.dumps(value)
    if isinstance(value, list):
        return "[" + ", ".join(_toml_value(item) for item in value) + "]"
    raise ValueError(f"a [tool.mutmut] value of type {type(value).__name__} cannot be written")


def write_pyproject(pyproject: Path, values: dict) -> None:
    """Replace the `[tool.mutmut]` section of `pyproject` with `values`,
    keeping every other line; a file that then does not read back as
    `values` (a table written with dotted keys) raises ValueError."""
    lines = pyproject.read_text().splitlines() if pyproject.is_file() else []
    kept: list[str] = []
    inside = False
    for line in lines:
        if SECTION.match(line):
            inside = True
            continue
        if inside and HEADER.match(line):
            inside = False
        if not inside:
            kept.append(line)
    while kept and not kept[-1].strip():
        kept.pop()
    section = ["[tool.mutmut]"] + [f"{key} = {_toml_value(value)}" for key, value in values.items()]
    text = "\n".join(kept + ([""] if kept else []) + section) + "\n"
    try:
        written = tomllib.loads(text).get("tool", {}).get("mutmut")
    except tomllib.TOMLDecodeError as error:
        written = error
    if written != values:
        raise ValueError(f"the [tool.mutmut] table of {pyproject.name} cannot be rewritten: "
                         "write it as a [tool.mutmut] section")
    pyproject.write_text(text)


def write_setup_cfg(setup_cfg: Path, values: dict) -> None:
    """Set `source_paths` and `only_mutate` in the `[mutmut]` section of
    `setup_cfg`, as mutmut reads lists: one per line."""
    parser = configparser.ConfigParser()
    parser.read_string(setup_cfg.read_text())
    for key in ("source_paths", "only_mutate"):
        parser.set("mutmut", key, "\n" + "\n".join(values[key]))
    with setup_cfg.open("w") as stream:
        parser.write(stream)


# the results


def statuses(root: Path, files: list[str], notes: list[str]) -> dict[str, dict[str, str]]:
    """Per file, each mutant's status from `mutants/<file>.meta`; a file
    without one has no mutant, one mutmut was stopped while writing is a note."""
    found: dict[str, dict[str, str]] = {}
    for path in files:
        meta = root / "mutants" / f"{path}.meta"
        if not meta.is_file():
            continue
        try:
            codes = json.loads(meta.read_text())["exit_code_by_key"]
        except (ValueError, KeyError, TypeError):
            notes.append(f"{path}: mutmut's results file is unreadable, its mutants are not counted")
            continue
        found[path] = {name: STATUS.get(code, "suspicious") for name, code in codes.items()}
    return found


def score(counts: dict[str, int]) -> int | None:
    """The killed share in percent, `None` with no counted mutant."""
    counted = sum(n for status, n in counts.items() if status not in UNCOUNTED)
    if not counted:
        return None
    return round(100 * sum(counts.get(status, 0) for status in KILLED) / counted)


# the command


def _tail(text: str) -> str:
    return "\n".join(text.strip().splitlines()[-TAIL:])


def _env(output: Path) -> dict:
    env = {key: value for key, value in os.environ.items() if key != "VIRTUAL_ENV"}
    env.update({"UV_PYTHON_DOWNLOADS": "never", "TMPDIR": str(output), "PYTHONDONTWRITEBYTECODE": "1",
                "HYPOTHESIS_STORAGE_DIRECTORY": str(output / ".hypothesis")})
    return env


def _setup(copy: Path, project: dict, locked: bool) -> list[list[str]]:
    """The commands that build the copy's `.venv` with mutmut and pytest."""
    if locked:
        commands = [["uv", "sync", "--frozen", "--all-extras", "--quiet"]]
    else:
        groups = [arg for name in project.get("dependency-groups", {}) for arg in ("--group", name)]
        commands = [["uv", "venv", "--quiet", "--allow-existing"],
                    ["uv", "pip", "install", "--quiet", "-e", ".", "-r", "pyproject.toml", "--all-extras", *groups]]
    return commands + [["uv", "pip", "install", "--quiet", "--python", ".venv/bin/python", MUTMUT, "pytest"]]


def emit(obj: dict, code: int = 0) -> None:
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    output = Path(os.environ["KEEL_INPUT_OUTPUT"])
    copy = Path(os.environ["KEEL_INPUT_DIR"])
    files = [line.strip().removeprefix("- ").strip() for line in os.environ.get("KEEL_INPUT_FILES", "").splitlines()]
    files = [path for path in files if path]
    asked = float(os.environ.get("KEEL_INPUT_MAX_MINUTES") or 20)
    minutes = min(asked, MAX_MINUTES)
    result = {"state": "", "reason": "", "configured": False, "score": None, "files": [],
              "mutants": {}, "survivors": [], "unjudged": 0, "notes": []}
    if asked > MAX_MINUTES:
        result["notes"].append(f"max_minutes {asked:g} is above {MAX_MINUTES}, the most the step allows: "
                               f"mutmut was capped at {MAX_MINUTES}")

    found, origin = settings(copy, output)
    values, kept, configured = table(found, files, copy)
    result.update(configured=configured, files=kept)
    if not kept:
        emit({**result, "state": "nothing", "reason": "no changed file is one mutmut may mutate"}, NOTHING)
    try:
        if origin == "setup.cfg":
            write_setup_cfg(copy / "setup.cfg", values)
        else:
            write_pyproject(copy / "pyproject.toml", values)
    except ValueError as error:
        emit({**result, "state": "failed_env", "reason": str(error)}, FAILED_ENV)

    env = _env(output)
    project = tomllib.loads(_kept(copy, output, "pyproject.toml").read_text())
    for command in _setup(copy, project, (copy / "uv.lock").is_file()):
        done = subprocess.run(command, cwd=copy, env=env, capture_output=True, text=True, check=False)
        if done.returncode != 0:
            emit({**result, "state": "failed_env",
                  "reason": f"{' '.join(command)} exited {done.returncode}:\n{_tail(done.stdout + done.stderr)}"},
                 FAILED_ENV)

    # mutmut keeps a past run's results in mutants/: a rerun starts afresh
    shutil.rmtree(copy / "mutants", ignore_errors=True)
    mutmut = str(copy / ".venv" / "bin" / "mutmut")
    process = subprocess.Popen([mutmut, "run", "--max-children", str(os.cpu_count() or 4)], cwd=copy, env=env,
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                               start_new_session=True)
    state, code = "done", 0
    try:
        out, _ = process.communicate(timeout=minutes * 60)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        out, _ = process.communicate()
        state, code = "timeout", TIMEOUT
        result["reason"] = f"mutmut was stopped after {minutes:g} minutes; the statuses written so far are counted"
    if state == "done" and process.returncode != 0:
        emit({**result, "state": "failed_env",
              "reason": f"mutmut run exited {process.returncode}:\n{_tail(out)}"}, FAILED_ENV)

    found_statuses = statuses(copy, kept, result["notes"])
    counts = Counter(status for mutants in found_statuses.values() for status in mutants.values())
    survivors = [(name, path) for path, mutants in found_statuses.items()
                 for name, status in mutants.items() if status in SURVIVING]
    listed = []
    for name, path in survivors[:MAX_SURVIVORS]:
        shown = subprocess.run([mutmut, "show", name], cwd=copy, env=env, capture_output=True, text=True,
                               check=False)
        diff = "\n".join(line for line in shown.stdout.splitlines() if not line.startswith("# "))
        listed.append({"name": name, "file": path, "diff": diff.strip()})
    emit({**result, "state": state, "score": score(dict(counts)), "mutants": dict(counts),
          "survivors": listed, "unjudged": max(0, len(survivors) - MAX_SURVIVORS)}, code)


if __name__ == "__main__":
    main()
