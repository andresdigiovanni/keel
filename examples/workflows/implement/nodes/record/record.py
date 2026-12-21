#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `record` node: decisions reach `decisions.md`.

Appends to `$KEEL_ARTIFACTS/decisions.md` what the named steps decided, read
from keel's run store: an approval's `comment` (a person's answers, where a
`Test-Exempt: <reason>` line exempts the change from `verify`'s red proof)
and an agent's `decisions` list, one line each, for the report. An agent
never exempts its own change: a `Test-Exempt:` line in its decisions is
dropped. A step without output — it was skipped — or with nothing decided
adds nothing.
"""

from __future__ import annotations

import json
import os
import re
import sys
from pathlib import Path
from typing import NoReturn


PREFIX = "KEEL_INPUT_"


def inputs() -> dict[str, str]:
    """Collect `KEEL_INPUT_<NAME>` variables as `{"<name>": value}` (lower-cased)."""
    return {
        name[len(PREFIX):].lower(): value
        for name, value in os.environ.items()
        if name.startswith(PREFIX) and len(name) > len(PREFIX)
    }


def io_artifacts() -> Path:
    """Return this run's `$KEEL_ARTIFACTS`, creating it if it is missing."""
    path = Path(os.environ["KEEL_ARTIFACTS"])
    path.mkdir(parents=True, exist_ok=True)
    return path


def io_iteration(text: str) -> int:
    """The loop iteration input as an int, 0 when absent or malformed. In a
    keel loop `loop.iteration` starts at 1 and the run store names the step's
    directory `steps/<id>.<n>`; outside a loop iteration 0 is the bare
    `steps/<id>`."""
    try:
        return int(text)
    except ValueError:
        return 0


def emit(obj: dict, code: int = 0) -> NoReturn:
    """Print `obj` as the command's single JSON output line, then exit with `code`."""
    print(json.dumps(obj))
    sys.exit(code)


def read_json(path: Path) -> dict:
    """Read a JSON object from `path`."""
    with open(path) as stream:
        return json.load(stream)


def step_output(step: str, iteration: int = 0, artifacts_dir: Path | None = None) -> dict | None:
    """Read a previous step's output from keel's run store.

    Iteration 0 addresses `steps/<step>`; a loop iteration `n` addresses
    `steps/<step>.<n>`. The store lives beside `$KEEL_ARTIFACTS`;
    `artifacts_dir` overrides it for the caller that already holds the path.
    Returns `None` when the step has no output yet.
    """
    if iteration:
        name = f"{step}.{iteration}"
    else:
        name = step
    root = artifacts_dir if artifacts_dir is not None else Path(os.environ["KEEL_ARTIFACTS"])
    path = root.parent / "steps" / name / "output.json"
    if not path.is_file():
        return None
    return read_json(path)


# exemption marker a `decisions.md` line may start with; the same pattern as
# verify/verify.py's EXEMPT_LINE, which grants the exemption this one strips
EXEMPT_LINE = re.compile(r"^\s*Test-Exempt:\s*(\S.*)$")


def _entries(output: dict | None) -> list[str]:
    if not isinstance(output, dict):
        return []
    entries: list[str] = []
    comment = output.get("comment")
    if isinstance(comment, str) and comment.strip():
        entries.append(comment.strip())
    decisions = output.get("decisions")
    if isinstance(decisions, list):
        for item in decisions:
            if not isinstance(item, str):
                continue
            kept = "\n".join(line for line in item.splitlines() if not EXEMPT_LINE.match(line)).strip()
            if kept:
                entries.append(kept)
    return entries


def record(artifacts: Path, steps: list[str], iteration: int) -> dict:
    """Append the decisions of `steps` (at `iteration`, 0 outside a loop)."""
    blocks: list[str] = []
    recorded = 0
    for step in steps:
        entries = _entries(step_output(step, iteration, artifacts_dir=artifacts))
        if not entries:
            continue
        title = f"## {step} (iteration {iteration})" if iteration else f"## {step}"
        blocks.append(title + "\n\n" + "\n".join(entries) + "\n\n")
        recorded += len(entries)
    if blocks:
        with open(artifacts / "decisions.md", "a") as stream:
            stream.write("".join(blocks))
    return {"recorded": recorded}


def main(inp: dict[str, str] | None = None) -> None:
    inp = inputs() if inp is None else inp
    steps = inp.get("steps", "").replace(",", " ").split()
    iteration = io_iteration(inp.get("iteration", "0"))
    emit(record(io_artifacts(), steps, iteration))


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"record: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"record: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
