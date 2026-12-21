#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `settle` node: one iteration's feedback.

Joins the iteration's `checks/*.json` (a record stamped with another
iteration is left out) with the review verdicts — the `review` workflow's
result, the iteration's `review` step output, which it writes to
`review/findings.json` and `verdicts.json` with its iteration marker for
the report; files an earlier iteration wrote are trusted only when the
marker matches — and the PBT audit — the `pbt`
workflow's result, the iteration's `pbt` step output, which it writes to
`pbt/findings.json`, `verdicts.json` and `audit.json` for the report;
empty, with an audit that did not run, when the iteration has none —
and the mutation run — the `mutation` workflow's result, written to
`mutation/result.json` for the report and judged as `checks/mutation.json`:
a run that did not finish fails; in a repository with a mutmut table so do
an environment it could not run in and a survivor the judge proved a
missing test (without one, each is a note); a timeout alone blocks nothing —
into `feedback.md`: each
failing check with its detail, each blocking finding with its
where/trigger/outcome. Ok (`done`, exit 0) when every present check
passes and nothing blocks; `again` (exit 10) otherwise. A step that did
not run is a note.
"""

from __future__ import annotations

import json
import os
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


def write_json(path: Path, obj) -> None:
    """Write `obj` as JSON to `path`, creating parent directories."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as stream:
        json.dump(obj, stream, indent=2)
        stream.write("\n")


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


def settle(artifacts: Path, iteration: int = 0) -> dict:
    """Join the review files `settle` wrote.

    The files carry the iteration that wrote them; files from another
    iteration are stale — a previous loop's findings — and read as empty.
    """
    findings_doc = read_json(artifacts / "review" / "findings.json")
    verdicts_doc = read_json(artifacts / "review" / "verdicts.json")
    if findings_doc.get("iteration", iteration) != iteration:
        return {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}
    if verdicts_doc.get("iteration", iteration) != iteration:
        return {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}
    return join(findings_doc.get("findings", []), verdicts_doc.get("verdicts", []))


AGAIN = 10


AUDIT_LISTS = ("covered", "not_covered", "weak_properties", "open_questions")


def _pbt_files(out: Path, iteration: int, notes: list[str]) -> None:
    """Write `pbt/findings.json`, `pbt/verdicts.json` and `pbt/audit.json`,
    stamped with `iteration`, from the iteration's `pbt` step output: the
    pbt workflow's result. No output — the step did not run — or keel's
    `{error, run_id}` of a pbt run that crashed is no audit: empty lists and
    an audit that did not run, never a file an earlier iteration left."""
    try:
        audit = step_output("pbt", iteration)
    except (OSError, ValueError):
        audit = None
    if not isinstance(audit, dict) or not isinstance(audit.get("findings"), list):
        notes.append("pbt: no audit this iteration")
        audit = {}
    lists = {
        key: [item for item in audit.get(key) or [] if isinstance(item, dict)]
        for key in ("findings", "verdicts")
    }
    coverage = {
        "state": audit.get("state") if isinstance(audit.get("state"), str) else "not_run",
        "reason": audit.get("reason") if isinstance(audit.get("reason"), str) else "",
        **{key: [str(item) for item in audit.get(key) or []] for key in AUDIT_LISTS},
    }
    for key in ("findings", "verdicts"):
        write_json(out / "pbt" / f"{key}.json", {key: lists[key], "iteration": iteration})
    write_json(out / "pbt" / "audit.json", {**coverage, "iteration": iteration})


def _review_files(out: Path, iteration: int) -> None:
    """Write `review/findings.json` and `review/verdicts.json`, stamped with
    `iteration`, from the iteration's `review` step output: the review
    workflow's result. No output — the step did not run — or keel's
    `{error, run_id}` of a review run that crashed writes nothing, so what
    an earlier iteration wrote stays, marked with its own iteration."""
    try:
        result = step_output("review", iteration)
    except (OSError, ValueError):
        return
    if not isinstance(result, dict):
        return
    lists = {key: result.get(key) for key in ("findings", "verdicts")}
    if not all(isinstance(items, list) for items in lists.values()):
        return
    for key, items in lists.items():
        write_json(
            out / "review" / f"{key}.json",
            {key: [item for item in items if isinstance(item, dict)], "iteration": iteration},
        )


def _checks(
    out: Path, iteration: int, failing: list[str], notes: list[str]
) -> list[tuple[str, dict]]:
    """Every `checks/*.json` of the iteration as `(name, record)`, sorted by
    name; an unreadable file is a failing check with a detail of its own.
    A record that carries an `iteration` other than this one (left by an
    earlier iteration) is left out with a note."""
    entries: list[tuple[str, dict]] = []
    directory = out / "checks"
    if not directory.is_dir():
        return entries
    for path in sorted(directory.glob("*.json")):
        try:
            record = read_json(path)
        except (OSError, ValueError) as error:
            record = {"ok": False, "problems": [f"checks/{path.name} is unreadable: {error}"]}
            notes.append(f"checks/{path.name} is unreadable")
        stamped = record.get("iteration", iteration)
        if stamped != iteration:
            notes.append(
                f"{path.stem}: left out, written by iteration {stamped}, not {iteration}"
            )
            continue
        if not record.get("ok"):
            failing.append(path.stem)
        entries.append((path.stem, record))
    return entries


def _finding_lines(finding: dict) -> list[str]:
    """One finding as markdown: title, then where/trigger/outcome/fix."""
    lines = [f"- **{finding.get('title', finding.get('id', 'a finding'))}**"]
    for key in ("where", "trigger", "outcome", "fix"):
        if finding.get(key):
            lines.append(f"  - {key}: {finding[key]}")
    return lines


def _mutation_check(out: Path, iteration: int, notes: list[str]) -> None:
    """From the iteration's `mutation` step output, write
    `mutation/result.json` and `checks/mutation.json`, both stamped with
    `iteration`. No output (the step did not run) writes nothing."""
    try:
        result = step_output("mutation", iteration)
    except (OSError, ValueError):
        result = None
    if not isinstance(result, dict) or not isinstance(result.get("state"), str):
        notes.append("mutation: no run this iteration")
        return
    write_json(out / "mutation" / "result.json", {**result, "iteration": iteration})
    problems: list[str] = []
    reason = result.get("reason") or "no reason recorded"
    if result["state"] == "not_run":
        problems.append(f"the mutation run did not finish: {reason}")
    elif result["state"] == "failed_env" and result.get("configured"):
        problems.append(f"the repository asks for mutation testing, and it could not run: {reason}")
    elif result["state"] == "failed_env":
        notes.append(f"mutation (advisory) did not measure: {reason}")
    missing = [v for v in result.get("verdicts") or [] if isinstance(v, dict) and v.get("verdict") == "missing_test"]
    if missing and result.get("configured"):
        tests = {t.get("path"): t.get("content", "") for t in result.get("tests") or [] if isinstance(t, dict)}
        for verdict in missing:
            problem = f"{verdict.get('mutant')} survives: {verdict.get('reason', '')}"
            content = tests.get(verdict.get("test"))
            if content:
                problem += (
                    f" — this test kills it, proven in the mutation run's copy (it is not in this"
                    f" worktree: write it here): `{verdict.get('test')}`\n\n```python\n{content.rstrip()}\n```"
                )
            problems.append(problem)
    elif missing:
        plural = "mutant needs" if len(missing) == 1 else "mutants need"
        notes.append(f"mutation (advisory): {len(missing)} surviving {plural} a test")
    write_json(out / "checks" / "mutation.json", {
        "ok": not problems, "iteration": iteration, "problems": problems, "state": result["state"],
        "configured": bool(result.get("configured")), "score": result.get("score"),
    })


def _feedback(
    iteration: int,
    checks: list[tuple[str, dict]],
    joined: dict,
    feedback_notes: list[str],
) -> str:
    """The iteration's `feedback.md`."""
    lines = [f"# Iteration {iteration} feedback", ""]
    failing = [name for name, record in checks if not record.get("ok")]
    if failing:
        lines.append("## Failing checks")
        lines.append("")
        for name, record in checks:
            if record.get("ok"):
                continue
            lines.append(f"### {name}")
            for problem in record.get("problems") or []:
                lines.append(f"- {problem}")
            lines.append("")
    else:
        lines.append("## Checks")
        lines.append("")
        lines.append(
            f"every present check passes ({len(checks)} in total): no failing check."
        )
        lines.append("")

    lines.append("## Findings")
    lines.append("")
    if joined["blocking"]:
        lines.append("### Blocking findings")
        lines.append("")
        for entry in joined["confirmed"]:
            if entry.get("severity") in BLOCKING:
                lines.append(f"#### {entry.get('severity', '?')}: {entry.get('title', '')}")
                lines.append("")
                lines.extend(_finding_lines(entry))
                if entry.get("evidence"):
                    lines.append(f"  - evidence: {entry['evidence']}")
                lines.append("")
    else:
        lines.append("no finding blocks this iteration.")
        lines.append("")

    minors = [
        entry for entry in joined["confirmed"]
        if entry.get("severity") not in BLOCKING
    ]
    if minors:
        lines.append("### Confirmed minor findings")
        lines.append("")
        for entry in minors:
            lines.extend(_finding_lines(entry))
            lines.append("")
    if joined["unproven"]:
        lines.append("### Unproven findings")
        lines.append("")
        lines.append(
            "these findings have no confirming verdict; treat them as "
            "leads, not as work:"
        )
        lines.append("")
        for finding in joined["unproven"]:
            lines.extend(_finding_lines(finding))
            lines.append("")
    if feedback_notes:
        lines.append("### Notes")
        lines.append("")
        for note in feedback_notes:
            lines.append(f"- {note}")
        lines.append("")
    return "\n".join(lines)


def _review_and_pbt(artifacts: Path, iteration: int, notes: list[str]) -> dict:
    """The iteration's joined verdicts: the review's, plus the PBT's.

    Both use the finding/verdict shape, so both join through
    `join`; the review files carry their own iteration marker and
    are only trusted when it matches, the pbt files were written for this
    iteration just before.
    """
    joined = {"confirmed": [], "unproven": [], "blocking": 0}
    if (artifacts / "review" / "findings.json").is_file():
        doc = read_json(artifacts / "review" / "findings.json")
        if doc.get("iteration", iteration) != iteration:
            notes.append(
                f"review: review files are from iteration "
                f"{doc.get('iteration')}, not {iteration}"
            )
        else:
            joined = settle(artifacts, iteration)
    else:
        notes.append("review: no review files this iteration")
    pbt = read_json(artifacts / "pbt" / "findings.json")
    part = join(
        pbt.get("findings", []),
        read_json(artifacts / "pbt" / "verdicts.json").get("verdicts", []),
    )
    return {
        "confirmed": joined["confirmed"] + part["confirmed"],
        "unproven": joined["unproven"] + part["unproven"],
        "blocking": joined["blocking"] + part["blocking"],
    }


def run(artifacts: Path, iteration: int = 0) -> dict:
    """One iteration's settlement: checks, review verdicts, PBT.

    Writes the review files from the `review` step output and the pbt
    files from the `pbt` step output, reads every `checks/*.json` present
    and the review and pbt files, then writes `feedback.md`. Returns
    `{ok, checks, failing, blocking, confirmed, unproven, notes}`.
    """
    notes: list[str] = []
    _review_files(artifacts, iteration)
    _pbt_files(artifacts, iteration, notes)
    _mutation_check(artifacts, iteration, notes)
    failing: list[str] = []
    checks = _checks(artifacts, iteration, failing, notes)
    joined = _review_and_pbt(artifacts, iteration, notes)
    ok = not failing and not joined["blocking"]
    (artifacts / "feedback.md").write_text(
        _feedback(iteration, checks, joined, notes)
    )
    return {
        "ok": ok,
        "checks": [name for name, _record in checks],
        "failing": failing,
        **joined,
        "notes": notes,
    }


def main(inp: dict[str, str] | None = None) -> None:
    """The `settle` command: json on stdout on every path."""
    inp = inputs() if inp is None else inp
    out = io_artifacts()
    iteration = io_iteration(inp.get("iteration", "0"))
    try:
        result = run(out, iteration)
    except Exception as error:
        result = {
            "ok": False,
            "checks": [],
            "failing": ["settle"],
            "confirmed": [],
            "unproven": [],
            "blocking": 0,
            "notes": [f"settle: {type(error).__name__}: {error}"],
        }
    emit(result, 0 if result["ok"] else AGAIN)


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"settle: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"settle: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
