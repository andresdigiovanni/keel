#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""pbt-settle: the pbt workflow's result, the whole audit in one output.

Reads `pbt-resolve` (a blocked target, its reason), `pbt-scope`, `pbt` and
`pbt-verify` from this run's store (beside
`$KEEL_ARTIFACTS`) and prints `{state, reason, covered, not_covered,
weak_properties, open_questions, findings, verdicts, tests, notes}`: the
audit's own fields when it ran; `skipped` with pbt-scope's reason when there
was nothing to audit; `not_run` otherwise. `tests` holds each test file the
audit listed (a relative path is the copy's), read from its working directory
(`{path, content}`, the path relative to the copy). Then removes the audit's
output directory, only a
`pbt-*` directory right under the system's temporary directory. An unusable
output, or a listed test outside the working directory or missing, is a note.
Always exits 0: whoever calls the workflow decides what a confirmed finding
blocks. Standard library only.
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

LISTS = ("covered", "not_covered", "weak_properties", "open_questions")
FINDING_KEYS = ("id", "lens", "title", "where", "trigger", "outcome", "fix")


def _output(step: str, notes: list[str]) -> dict | None:
    path = Path(os.environ["KEEL_ARTIFACTS"]).parent / "steps" / step / "output.json"
    if not path.is_file():
        return None
    try:
        output = json.loads(path.read_text())
    except (OSError, ValueError):
        notes.append(f"{step}: malformed output file")
        return None
    return output if isinstance(output, dict) else None


def _items(output: dict | None, key: str, step: str, notes: list[str]) -> list[dict]:
    if output is None:
        return []
    if not isinstance(output.get(key), list):
        notes.append(f"{step}: output has no {key} list")
        return []
    return [item for item in output[key] if isinstance(item, dict)]


def _home(scoped: dict | None) -> Path | None:
    """The audit's output directory, when pbt-scope made it."""
    if scoped is None or not isinstance(scoped.get("output"), str) or not scoped["output"]:
        return None
    home = Path(scoped["output"]).resolve()
    if home.parent != Path(tempfile.gettempdir()).resolve() or not home.name.startswith("pbt-"):
        return None
    return home


def _tests(listed, home: Path | None, notes: list[str]) -> list[dict]:
    tests = []
    for entry in listed if isinstance(listed, list) else []:
        if not isinstance(entry, str):
            continue
        path = Path(entry)
        if not path.is_absolute() and home is not None:
            path = home / "code" / path
        path = path.resolve()
        if home is None or not path.is_relative_to(home):
            notes.append(f"pbt: test {entry} is outside the audit's working directory")
        elif not path.is_file():
            notes.append(f"pbt: test {entry} was not found")
        else:
            copy = home / "code"
            shown = path.relative_to(copy) if path.is_relative_to(copy) else path.relative_to(home)
            tests.append({"path": str(shown), "content": path.read_text(errors="replace")})
    return tests


def settle() -> dict:
    notes: list[str] = []
    resolved = _output("pbt-resolve", notes)
    scoped = _output("pbt-scope", notes)
    ran = _output("pbt", notes)
    verified = _output("pbt-verify", notes)
    home = _home(scoped)
    audit: dict = {"state": "not_run", "reason": "", **{key: [] for key in LISTS}}
    if resolved is not None and isinstance(resolved.get("reason"), str) and resolved["reason"]:
        audit["reason"] = f"the target could not be resolved: {resolved['reason']}"
    if ran is not None:
        for key in ("state", "reason"):
            if isinstance(ran.get(key), str):
                audit[key] = ran[key]
        for key in LISTS:
            if isinstance(ran.get(key), list):
                audit[key] = [str(item) for item in ran[key]]
    elif scoped is not None and not scoped.get("dir"):
        audit.update(state="skipped", reason=str(scoped.get("reason", "")))
    elif scoped is not None:
        audit["reason"] = "the change was in scope, but the audit left no output"
    findings = [{key: f[key] for key in FINDING_KEYS if key in f} for f in _items(ran, "findings", "pbt", notes)]
    tests = _tests(ran.get("tests") if ran else None, home, notes)
    if home is not None:
        shutil.rmtree(home, ignore_errors=True)
    return {**audit, "findings": findings, "verdicts": _items(verified, "verdicts", "pbt-verify", notes),
            "tests": tests, "notes": notes}


def main() -> None:
    print(json.dumps(settle()))
    sys.exit(0)


if __name__ == "__main__":
    main()
