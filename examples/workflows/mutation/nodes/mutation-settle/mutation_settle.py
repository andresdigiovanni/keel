#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""mutation-settle: the mutation workflow's result, the run and its judged survivors in one output.

Reads `mutation-resolve` (a blocked target, its reason), `mutation-scope`,
`mutation-run` and `mutation-judge` from this run's
store (beside `$KEEL_ARTIFACTS`) and prints `{state, reason, configured,
score, threshold, files, mutants, survivors, unjudged, verdicts, tests,
notes}`: the run's own fields when it ran; `skipped` with mutation-scope's
reason when there was nothing to mutate; `not_run` with mutation-resolve's
reason when the target could not be resolved, or when the run left no
output, or the judge none for the survivors it was given (the workflow runs
this step past a crashed run or judge, so the copy always goes). `tests`
holds the test each `missing_test` verdict names (a relative path is the
copy's), read from the copy (`{path, content}`, the path relative to the
copy). Then removes the
run's output directory, only a `mutation-*` directory right under the
system's temporary directory. A proving test outside the copy, or missing, is
a note. Always exits 0: whoever calls the workflow decides what a missing
test blocks. Standard library only.
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

THRESHOLD = 80
RUN_KEYS = ("state", "reason", "configured", "score", "files", "mutants", "survivors", "unjudged")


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


def _home(scoped: dict | None) -> Path | None:
    """The run's output directory, when mutation-scope made it."""
    if scoped is None or not isinstance(scoped.get("output"), str) or not scoped["output"]:
        return None
    home = Path(scoped["output"]).resolve()
    if home.parent != Path(tempfile.gettempdir()).resolve() or not home.name.startswith("mutation-"):
        return None
    return home


def _test(entry: str, home: Path | None, notes: list[str]) -> dict | None:
    copy = home / "code" if home is not None else None
    path = Path(entry)
    if not path.is_absolute() and copy is not None:
        path = copy / path
    path = path.resolve()
    if copy is None or not path.is_relative_to(copy.resolve()):
        notes.append(f"mutation-judge: test {entry} is outside the copy")
        return None
    if not path.is_file():
        notes.append(f"mutation-judge: test {entry} was not found")
        return None
    return {"path": str(path.relative_to(copy.resolve())), "content": path.read_text(errors="replace")}


def settle() -> dict:
    notes: list[str] = []
    resolved = _output("mutation-resolve", notes)
    scoped = _output("mutation-scope", notes)
    ran = _output("mutation-run", notes)
    judged = _output("mutation-judge", notes)
    home = _home(scoped)
    result: dict = {"state": "not_run", "reason": "", "configured": False, "score": None,
                    "threshold": THRESHOLD, "files": [], "mutants": {}, "survivors": [], "unjudged": 0}
    if resolved is not None and isinstance(resolved.get("reason"), str) and resolved["reason"]:
        result["reason"] = f"the target could not be resolved: {resolved['reason']}"
    if ran is not None:
        result.update({key: ran[key] for key in RUN_KEYS if key in ran})
        notes.extend(str(note) for note in ran.get("notes", []))
        if result["survivors"] and judged is None:
            result.update(state="not_run", reason="the judge left no verdicts for the surviving mutants")
    elif scoped is not None and not scoped.get("dir"):
        result.update(state="skipped", reason=str(scoped.get("reason", "")))
    elif scoped is not None:
        result["reason"] = "the change was in scope, but the run left no output"
    verdicts = [v for v in (judged or {}).get("verdicts", []) if isinstance(v, dict)]
    tests = []
    for verdict in verdicts:
        if verdict.get("verdict") == "missing_test" and isinstance(verdict.get("test"), str) and verdict["test"]:
            test = _test(verdict["test"], home, notes)
            if test is not None and test not in tests:
                tests.append(test)
    if home is not None:
        shutil.rmtree(home, ignore_errors=True)
    return {**result, "verdicts": verdicts, "tests": tests, "notes": notes}


def main() -> None:
    print(json.dumps(settle()))
    sys.exit(0)


if __name__ == "__main__":
    main()
