#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `report` node: the run's proof.

First writes the pull request's description (`describe_write`). Then joins
the artifacts into `report.md`: each requirement with the tests the
implement agent mapped to it (`requirement_tests` of its last output), the
change's tests listed once when a requirement has no mapping, each check
with its command and result, the mutation run and its judged survivors, the
PBT audit, the decisions, the follow-ups, the branch and the worktree path.
The command prints `{report}`.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import NoReturn


def git_run(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    """Run a git command in `cwd`, capturing output, never raising."""
    return subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )


def git_has_origin(cwd: Path) -> bool:
    return git_run(cwd, "remote", "get-url", "origin").returncode == 0


def git_start_point(cwd: Path, default: str) -> str:
    """The ref a run branches from and merges back into: `origin/<default>`,
    or the local `<default>` in a repository without an origin."""
    return f"origin/{default}" if git_has_origin(cwd) else default


def git_run_base(root: Path, facts: dict) -> str:
    """The commit the run's change is measured from: the merge-base with
    the start point, else the repository's first commit."""
    default = facts.get("default_branch") or ""
    if default:
        merge = git_run(root, "merge-base", "HEAD", git_start_point(root, default))
        if merge.returncode == 0 and merge.stdout.strip():
            return merge.stdout.strip()
    first = git_run(root, "rev-list", "--max-parents=0", "HEAD")
    if first.returncode == 0 and first.stdout.strip():
        return first.stdout.splitlines()[-1]
    return ""


def io_artifacts() -> Path:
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


def accepted(findings: list[dict], verdicts: list[dict]) -> list[dict]:
    """Each finding whose first verdict by id is `accepted`, merged with
    its verdict (`verdict`, `severity`, `evidence`) — the real findings
    whose risk a person's recorded decision accepted, listed so the
    person sees them before publishing. A verdict for a finding nobody
    reported is ignored."""
    by_id: dict[str, dict] = {}
    for verdict in verdicts:
        if isinstance(verdict, dict) and isinstance(verdict.get("id"), str):
            by_id.setdefault(verdict["id"], verdict)
    result: list[dict] = []
    for finding in findings:
        verdict = by_id.get(finding.get("id")) if isinstance(finding.get("id"), str) else None
        if verdict is not None and verdict.get("verdict") == "accepted":
            result.append(
                {
                    **finding,
                    "verdict": "accepted",
                    "severity": verdict.get("severity"),
                    "evidence": verdict.get("evidence"),
                }
            )
    return result


def _commits(root: Path, facts: dict) -> list[tuple[str, str]]:
    """`(short sha, subject)` of the branch's commits, oldest first."""
    base = git_run_base(root, facts)
    if not base:
        return []
    listing = git_run(root, "log", "--reverse", "--format=%h %s", f"{base}..HEAD")
    return [tuple(line.split(" ", 1)) for line in listing.stdout.splitlines() if " " in line]


def _verified(artifacts: Path) -> list[str]:
    """How verified: each command the run ran with its result."""
    lines: list[str] = []
    path = artifacts / "checks" / "verify.json"
    checks = (read_json(path).get("detail", {}).get("checks", {}) if path.is_file() else {})
    suite = checks.get("suite") or {}
    if suite.get("cmd"):
        lines.append(f"- `{suite['cmd']}`: {suite.get('summary') or 'exit ' + str(suite.get('code'))}")
    proof = checks.get("red-proof") or {}
    if proof.get("red"):
        lines.append(
            "- red proof: at the base commit, the change's tests fail: "
            + ", ".join(f"`{test}`" for test in proof["red"])
        )
    elif proof.get("exempt"):
        lines.append(f"- red proof: exempt — {proof['exempt']}")
    for name in ("lint", "hooks"):
        record = checks.get(name) or {}
        if record.get("cmd"):
            lines.append(f"- `{record['cmd']}`: exit {record.get('code')}")
    for name in ("mutation", "pre-push", "freshness"):
        path = artifacts / "checks" / f"{name}.json"
        if not path.is_file():
            continue
        record = read_json(path)
        if record.get("ran") is False:
            lines.append(f"- {name}: not run — {record.get('reason', 'no reason recorded')}")
            continue
        state = "ok" if record.get("ok") else "failing: " + "; ".join(record.get("problems") or [])
        if name == "mutation" and record.get("ok") and record.get("state") != "done":
            result_path = artifacts / "mutation" / "result.json"
            result = read_json(result_path) if result_path.is_file() else {}
            state = f"{record.get('state')} — {result.get('reason') or 'no reason recorded'}"
        if name == "freshness":
            state = f"{record.get('behind', 0)} commits behind the target, " + state
        lines.append(f"- {name}: {state}")
    return lines or ["- no check recorded"]


def _review_rounds(artifacts: Path) -> list[str]:
    """One line per build iteration's `review` step output (the review
    workflow's result), in order; an iteration whose review
    did not run (the implementer stopped to ask) leaves a gap, never the
    end. A review run that crashed leaves keel's `{error, run_id}` there
    instead: a gap too."""
    lines: list[str] = []
    steps = artifacts.parent / "steps"
    iterations = sorted(
        int(directory.name.partition(".")[2])
        for directory in (steps.glob("review.*") if steps.is_dir() else [])
        if directory.name.partition(".")[2].isdigit()
    )
    for iteration in iterations:
        output = step_output("review", iteration, artifacts_dir=artifacts)
        if output is None or "blocking" not in output:
            continue
        lines.append(
            f"- round {iteration}: {len(output.get('confirmed') or [])} findings confirmed"
            f" ({output.get('blocking', 0)} blocking),"
            f" {len(output.get('accepted') or [])} accepted by a person's decision,"
            f" {len(output.get('unproven') or [])} unproven"
        )
        for finding in output.get("accepted") or []:
            lines.append(
                f"  - accepted ({finding.get('severity') or 'no severity'}):"
                f" {finding.get('title', finding.get('id', ''))} — on: {finding.get('evidence', '')}"
            )
    return lines or ["- none recorded"]


def text(artifacts: Path, facts: dict) -> str:
    """The description's markdown."""
    spec = read_json(artifacts / "spec.json") if (artifacts / "spec.json").is_file() else {}
    root = Path(facts.get("root") or ".")
    commits = _commits(root, facts)
    tasks = spec.get("tasks") or []
    title = commits[0][1] if commits else (tasks[0].get("commit_subject", "") if tasks else "")
    lines = [f"# {title}", "", "## Why", "", spec.get("summary", ""), "", "## What changed", ""]
    for task in tasks:
        files = ", ".join(f"`{entry['path']}`" for entry in task.get("files", []))
        lines.append(f"- {task.get('commit_subject', '')} — {files}")
    lines += ["", "## Deliberately left out", ""]
    lines += [f"- {item}" for item in spec.get("followups") or []] or ["- nothing"]
    lines += ["", "## How verified", ""] + _verified(artifacts)
    if facts.get("ref"):
        lines += ["", "## Refs", "", f"- {facts['ref']}"]
    lines += ["", "## Provenance", ""]
    lines.append(
        f"- built by the keel `implement` run `{os.environ.get('KEEL_RUN_ID', '')}`"
        f" on `{facts.get('branch', '')}`, its commits:"
    )
    lines += [f"- {sha} {subject}" for sha, subject in commits]
    lines += ["", "## Review rounds", ""] + _review_rounds(artifacts)
    return "\n".join(lines) + "\n"


def describe_write(artifacts: Path, facts: dict) -> Path:
    """Write `description.md`, its path returned."""
    path = artifacts / "description.md"
    path.write_text(text(artifacts, facts))
    return path


def _change_paths(root: Path, facts: dict) -> list[str]:
    """The paths of the run's commits — the report runs after `commit`,
    so the tree is clean and the change lives in the branch's diff from
    its base."""
    base = git_run_base(root, facts)
    if not base:
        return []
    listing = git_run(root, "diff", "--name-only", "-z", base, "HEAD")
    if listing.returncode != 0:
        return []
    return [line for line in listing.stdout.split("\0") if line]


def _check_records(artifacts: Path) -> list[tuple[str, dict]]:
    """Every check as `(name, record)`: each `checks/<name>.json` — verify
    first, with its own ok/problems — plus verify's own nested checks
    (suite, red proof, lint, hooks, scope) that live inside its detail,
    after it: a reader of the report wants the whole story."""
    entries: list[tuple[str, dict]] = []
    directory = artifacts / "checks"
    if not directory.is_dir():
        return entries
    for path in sorted(directory.glob("*.json")):
        try:
            record = read_json(path)
        except (OSError, ValueError):
            continue
        entries.append((path.stem, record))
        if path.stem == "verify":
            nested = record.get("detail", {}).get("checks", {}) or {}
            entries.extend((f"verify: {name}", check) for name, check in nested.items())
    return entries


def _red_proof_ids(checks: list[tuple[str, dict]]) -> list[str]:
    """The red proof's test ids: the tests that failed at the base commit
    — the change's own proof — from verify's red-proof record."""
    for name, record in checks:
        if name == "verify: red-proof" and isinstance(record.get("red"), list):
            return record["red"]
    return []


def _change_tests(spec: dict, changed: list[str], red: list[str]) -> list[str]:
    """The tests of the change: the red proof's ids under the run's test
    files, else those files themselves (a test by convention or by the
    spec's `test` action)."""
    actions = task_actions(spec)
    test_files = [path for path in changed if is_test(path, actions)]
    ids = [
        test_id
        for test_id in red
        if any(test_id.startswith(f"{file}::") for file in test_files)
    ]
    return ids if ids else test_files


def _requirement_tests(artifacts: Path) -> dict[str, list[str]]:
    """The implement agent's `requirement_tests` from its last output in
    the run store beside `artifacts`; {} when it gave none."""
    steps = artifacts.parent / "steps"
    candidates: list[tuple[int, Path]] = []
    if steps.is_dir():
        for directory in steps.iterdir():
            name, _, suffix = directory.name.partition(".")
            if name == "implement" and (not suffix or suffix.isdigit()):
                candidates.append((int(suffix or 0), directory / "output.json"))
    for _n, path in sorted(candidates, reverse=True):
        if not path.is_file():
            continue
        try:
            output = read_json(path)
        except (OSError, ValueError):
            continue
        mapping = output.get("requirement_tests") if isinstance(output, dict) else None
        if isinstance(mapping, dict):
            return {
                str(key): [str(test) for test in value]
                for key, value in mapping.items()
                if isinstance(value, list)
            }
    return {}


def _findings(artifacts: Path) -> tuple[list[dict], list[dict]]:
    """The review's and PBT's findings and verdicts from their files."""
    findings: list[dict] = []
    verdicts: list[dict] = []
    for group in ("review", "pbt"):
        directory = artifacts / group
        if (directory / "findings.json").is_file():
            findings.extend(
                read_json(directory / "findings.json").get("findings", [])
            )
        if (directory / "verdicts.json").is_file():
            verdicts.extend(
                read_json(directory / "verdicts.json").get("verdicts", [])
            )
    return findings, verdicts


def _requirement_block(requirement: dict, tests: list[str] | None) -> list[str]:
    """One requirement as markdown: its cases and the tests the implementer
    mapped to it (`None`: no mapping)."""
    lines = [f"### {requirement.get('id', '?')} — {requirement.get('text', '')}", ""]
    for case in requirement.get("cases", []):
        lines.append(f"- case: {case.get('case', '')} → {case.get('expected', '')}")
    if tests is None:
        lines.append("- tests: not mapped by the implementer")
    elif tests:
        for test in tests:
            lines.append(f"- proven by `{test}`")
    else:
        lines.append("- not proven by a test in the change")
    lines.append("")
    return lines


def _mutation_lines(artifacts: Path) -> list[str]:
    """The mutation workflow's last result as markdown: blocking or
    advisory, the score or how the run ended, and every judged survivor."""
    path = artifacts / "mutation" / "result.json"
    if not path.is_file():
        return ["- no mutation run recorded"]
    result = read_json(path)
    mode = "blocking (mutmut table)" if result.get("configured") else "advisory (no mutmut table)"
    state = result.get("state", "not_run")
    if state in ("skipped", "nothing"):
        # nothing reached mutmut: whether the repository has a table was never read
        return [f"- {state} — {result.get('reason') or 'no reason recorded'}"]
    if state == "done":
        count = sum((result.get("mutants") or {}).values())
        files = ", ".join(result.get("files") or [])
        score = result.get("score")
        measured = f"score {score}%" if score is not None else "no counted mutant"
        lines = [f"- {mode}: {measured} against {result.get('threshold', 80)}%, {count} mutants in {files}"]
    else:
        lines = [f"- {mode}: {state} — {result.get('reason') or 'no reason recorded'}"]
    for verdict in result.get("verdicts") or []:
        label = "missing test" if verdict.get("verdict") == "missing_test" else "equivalent"
        lines.append(f"- {label}: `{verdict.get('mutant', '')}` — {verdict.get('reason', '')}")
    if result.get("unjudged"):
        lines.append(f"- {result['unjudged']} surviving mutants were not judged")
    return lines


def _accepted_lines(artifacts: Path) -> list[str]:
    """The last review round's findings a person's decision accepted, each
    with its severity, where it is and the answer cited: real defects that
    ship, so the person sees them before publishing."""
    directory = artifacts / "review"
    if not (directory / "findings.json").is_file() or not (directory / "verdicts.json").is_file():
        return ["- none"]
    lines: list[str] = []
    for finding in accepted(
        read_json(directory / "findings.json").get("findings", []),
        read_json(directory / "verdicts.json").get("verdicts", []),
    ):
        lines.append(
            f"- {finding.get('severity') or 'no severity'}: {finding.get('title', finding.get('id', ''))}"
            f" ({finding.get('where', '')})"
        )
        lines.append(f"  - accepted on: {finding.get('evidence', '')}")
    return lines or ["- none"]


def _check_line(name: str, record: dict) -> list[str]:
    """One check as markdown: ok/failing, its command, its result.

    The record's own `ok` decides when it has one; a nested verify check
    has none — its `code` does (0 ok, anything else failing), with its
    `problems` list or its single `problem` as the reason.
    """
    if "ok" in record:
        ok = bool(record["ok"])
    elif name == "verify: red-proof":
        # a red proof proves the work by failing at the base: its exit
        # code says nothing on its own — the ids it found do, and the
        # problem it recorded says why not
        ok = bool(record.get("red")) and not record.get("problem")
    elif "code" in record:
        ok = record["code"] == 0
    else:
        ok = bool(record.get("ran", True))
    mark = "ok" if ok else "FAILING"
    if record.get("skipped"):
        mark = f"not run: {record['skipped']}"
    if name == "verify: red-proof" and record.get("exempt"):
        # a person exempted the change from the proof: neither ok nor failing
        mark = f"exempt: {record['exempt']}"
    if record.get("ran") is False:
        # a check that did not run proves nothing: never "ok"
        reason = f"not run: {record['reason']}" if record.get("reason") else "not run"
        mark = reason if ok else f"FAILING ({reason})"
    lines = [f"- **{name}**: {mark}"]
    if record.get("cmd"):
        lines.append(f"  - command: `{record['cmd']}`")
    problems = list(record.get("problems") or [])
    if record.get("problem"):
        problems.append(record["problem"])
    for problem in problems:
        lines.append(f"  - problem: {problem}")
    if record.get("pre_existing"):
        lines.append(f"  - already failing before the change: {', '.join(record['pre_existing'])}")
    return lines


def write(artifacts: Path, facts: dict) -> Path:
    """The run's report: written to `artifacts/report.md`, its path returned.

    `facts` carries the worktree (`root`) and the default branch the
    change is measured against; the change is the branch's commits.
    """
    spec = (
        read_json(artifacts / "spec.json")
        if (artifacts / "spec.json").is_file()
        else {}
    )
    checks = _check_records(artifacts)
    findings, verdicts = _findings(artifacts)
    root = Path(facts.get("root") or ".")
    changed = _change_paths(root, facts)
    red = _red_proof_ids(checks)
    mapping = _requirement_tests(artifacts)

    lines: list[str] = ["# Implement report", ""]
    lines.append(f"- branch: `{facts.get('branch', '')}`")
    lines.append(f"- worktree: `{facts.get('root', '')}`")
    lines.append(f"- summary: {spec.get('summary', '')}")
    lines.append("")

    lines.append("## Requirements")
    lines.append("")
    unmapped = False
    for requirement in spec.get("requirements", []):
        tests = mapping.get(requirement.get("id", ""))
        unmapped = unmapped or tests is None
        lines.extend(_requirement_block(requirement, tests))
    lines.append("")

    if unmapped:
        # the change's tests, once: the implementer did not say which
        # requirement each proves
        lines.append("## Tests of the change")
        lines.append("")
        change_tests = _change_tests(spec, changed, red)
        for test in change_tests:
            lines.append(f"- `{test}`")
        if not change_tests:
            lines.append("- no test in the change")
        lines.append("")

    lines.append("## Checks")
    lines.append("")
    for name, record in checks:
        lines.extend(_check_line(name, record))
    lines.append("")

    lines.append("## Mutation")
    lines.append("")
    lines.extend(_mutation_lines(artifacts))
    lines.append("")

    lines.append("## Property-based testing")
    lines.append("")
    audit_path = artifacts / "pbt" / "audit.json"
    audit = read_json(audit_path) if audit_path.is_file() else {"state": "not_run"}
    if audit.get("state") != "ran":
        lines.append(
            f"- audit {audit.get('state', 'not_run')}: {audit.get('reason') or 'no reason recorded'}"
        )
    for label, key in (
        ("covered", "covered"),
        ("not covered", "not_covered"),
        ("weak property", "weak_properties"),
        ("open question", "open_questions"),
    ):
        for item in audit.get(key) or []:
            lines.append(f"- {label}: {item}")
    pbt_findings = [finding for finding in findings if finding.get("lens") == "pbt"]
    by_id = {verdict.get("id"): verdict for verdict in verdicts}
    if pbt_findings:
        for finding in pbt_findings:
            verdict = by_id.get(finding.get("id"), {})
            lines.append(
                f"- {finding.get('title', finding.get('id', 'a finding'))}"
                f" — {verdict.get('verdict', 'unproven')}"
                f" ({verdict.get('severity') or 'no severity'})"
            )
    else:
        lines.append("- no PBT finding recorded")
    lines.append("")

    lines.append("## Review findings a person accepted")
    lines.append("")
    lines.extend(_accepted_lines(artifacts))
    lines.append("")

    lines.append("## Decisions")
    lines.append("")
    for decision in spec.get("decisions", []):
        lines.append(
            f"- **{decision.get('id', '?')}**: {decision.get('question', '')}"
            f" → {decision.get('recommendation', '')}"
        )
    lines.append("")
    # what people answered and the implementer chose, as `record` wrote it;
    # its headings sit one level below the report's sections
    recorded = artifacts / "decisions.md"
    if recorded.is_file():
        for line in recorded.read_text().strip().splitlines():
            lines.append(f"#{line}" if line.startswith("## ") else line)
        lines.append("")

    lines.append("## Follow-ups")
    lines.append("")
    for followup in spec.get("followups", []):
        lines.append(f"- {followup}")
    lines.append("")
    path = artifacts / "report.md"
    path.write_text("\n".join(lines))
    return path


def main() -> None:
    """The `report` command: the pull request's description, then the
    report."""
    out = io_artifacts()
    facts = (
        read_json(out / "facts.json") if (out / "facts.json").is_file() else {}
    )
    root = os.environ.get("KEEL_WORKDIR") or facts.get("root") or os.getcwd()
    facts = {**facts, "root": root}
    describe_write(out, facts)
    report = write(out, facts)
    emit({"report": str(report)})


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"report: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"report: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
