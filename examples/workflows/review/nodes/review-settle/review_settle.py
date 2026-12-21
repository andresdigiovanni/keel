#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""review-settle: the review workflow's result, every finding with its verdict.

Reads `review-resolve` (a blocked target, its reason), the four reviewers
(`review-intent`, `review-correctness`, `review-tests`, `review-design`) and
`review-verify` from this run's store (beside `$KEEL_ARTIFACTS`) and prints
`{confirmed, unproven, accepted, blocking, findings, verdicts, open_questions,
notes}` — an unresolvable target leaves all empty and the reason as a note —
a finding confirmed at
a critical or important severity blocks; one with no verdict or an unproven
one is unproven, never blocking; one a person's recorded decision accepted is
listed, never blocking; a refuted one is dropped. What each lens could not
verify or set aside is an open question. A step without output (the workflow
runs this step only when none failed, so it was skipped) is a note, and so is
`review-scope`'s reason when there was no change to review. The lenses and the
verifier submit through `keel_submit`, whose arguments are their step's
`output_schema`, so their outputs need no checking here. Removes the temporary
copy `review-scope` reviewed in, working tree or head alike. Always exits 0:
whoever calls the workflow decides what `blocking` stops. Standard library
only.
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

LENS_STEPS = ("review-intent", "review-correctness", "review-tests", "review-design")
VERIFIER = "review-verify"

# a confirmed finding at one of these severities blocks
BLOCKING = frozenset({"critical", "important"})


def step_output(step: str):
    """A step's output from the run store; None when it has none."""
    path = Path(os.environ["KEEL_ARTIFACTS"]).parent / "steps" / step / "output.json"
    if not path.is_file():
        return None
    with open(path) as stream:
        return json.load(stream)


def _outputs(steps: tuple[str, ...], notes: list[str]) -> dict[str, dict]:
    """Each step's output by step; a step without one is a note."""
    found: dict[str, dict] = {}
    for step in steps:
        output = step_output(step)
        if output is None:
            notes.append(f"{step}: no output (skipped)")
        else:
            found[step] = output
    return found


def open_questions(lenses: dict[str, dict]) -> list[dict]:
    """What each lens could not verify or set aside, in lens order."""
    return [
        {"lens": step.removeprefix("review-"), "kind": kind, "text": text}
        for step, output in lenses.items()
        for kind in ("cannot_verify", "declined")
        for text in output.get(kind, [])
    ]


def join(findings: list[dict], verdicts: list[dict]) -> dict:
    """`{confirmed, unproven, accepted, blocking}`: each finding merged with
    the first verdict naming its id; a verdict for a finding nobody reported
    is ignored, and a finding whose verdict is neither confirmed, accepted
    nor unproven is dropped."""
    by_id: dict[str, dict] = {}
    for verdict in verdicts:
        if isinstance(verdict.get("id"), str):
            by_id.setdefault(verdict["id"], verdict)
    joined: dict = {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}
    for finding in findings:
        verdict = by_id.get(finding.get("id")) if isinstance(finding.get("id"), str) else None
        kind = verdict.get("verdict") if verdict is not None else None
        if kind in ("confirmed", "accepted"):
            entry = {**finding, "verdict": kind, "severity": verdict.get("severity"),
                     "evidence": verdict.get("evidence")}
            joined[kind].append(entry)
            if kind == "confirmed" and entry["severity"] in BLOCKING:
                joined["blocking"] += 1
        elif verdict is None or kind == "unproven":
            joined["unproven"].append(finding)
    return joined


def remove_clone(scoped) -> None:
    """Remove the copy `review-scope` reviewed in: a `keel-review-*` directory
    right under the temporary directory, working tree or head alike; the
    repository the change came from is never named `dir`."""
    if not isinstance(scoped, dict) or not scoped.get("dir"):
        return
    tree = Path(scoped["dir"]).resolve()
    if tree.parent == Path(tempfile.gettempdir()).resolve() and tree.name.startswith("keel-review-"):
        shutil.rmtree(tree, ignore_errors=True)


def settle() -> dict:
    notes: list[str] = []
    resolved = step_output("review-resolve")
    if resolved is not None and isinstance(resolved.get("reason"), str) and resolved["reason"]:
        notes.append(f"review-resolve: {resolved['reason']}")
    scoped = step_output("review-scope")
    if scoped and scoped.get("reason"):
        notes.append(f"review-scope: {scoped['reason']}")
    remove_clone(scoped)
    outputs = _outputs((*LENS_STEPS, VERIFIER), notes)
    lenses = {step: outputs[step] for step in LENS_STEPS if step in outputs}
    findings = [item for output in lenses.values() for item in output["findings"]]
    verdicts = outputs[VERIFIER]["verdicts"] if VERIFIER in outputs else []
    return {**join(findings, verdicts), "findings": findings, "verdicts": verdicts,
            "open_questions": open_questions(lenses), "notes": notes}


def main() -> None:
    print(json.dumps(settle()))
    sys.exit(0)


if __name__ == "__main__":
    main()
